//! Unit tests for glyph-scoped `LayerRenderSig.atlas_gen` invalidation across
//! `update_layer_render_reuse` and `sync_kept_layer_reuse`.

#![cfg(not(target_arch = "wasm32"))]

#[allow(unused_imports)]
use crate::RendererFxAccessExt as _;
use bytemuck::Zeroable;

use crate::{Instance, KIND_GLYPH, KIND_RECT, LayerSpec, NO_CLIP, OFFSCREEN_FORMAT, Offscreen, Renderer};

struct LiveHostHooks;

impl crate::HostDeviceHooks for LiveHostHooks {
    fn is_lost(&self) -> bool { false }
    fn error_gen(&self) -> u64 { 0 }
    #[cfg(not(target_arch = "wasm32"))]
    fn is_lost_or_terminal_failed(&self) -> bool { false }
    #[cfg(not(target_arch = "wasm32"))]
    fn with_live_device_for_trim(&self, _f: &mut dyn FnMut(&rune_gpu::Device)) {}
}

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

fn glyph_inst(rect: [f32; 4]) -> Instance {
    Instance {
        rect,
        fill: [1.0, 1.0, 1.0, 1.0],
        params: [0.0, KIND_GLYPH, 0.0, 0.0],
        uv: [0.0, 0.0, 0.05, 0.05],
        clip: NO_CLIP,
        ..Zeroable::zeroed()
    }
}

#[test]
fn glyph_free_layers_survive_atlas_content_gen_bump_while_glyph_layers_invalidate() {
    crate::install_fx_bootstrap();
    let Some((device, queue)) = test_device_and_queue() else {
        return;
    };
    let size = (256u32, 128u32);
    let mut renderer = Renderer::new(&device, OFFSCREEN_FORMAT);
    renderer.set_host_hooks(Some(std::sync::Arc::new(LiveHostHooks)));
    let target = Offscreen::new(&device, size.0, size.1);
    let mut atlas = rune_text::Atlas::new();

    // 3 isolated layers:
    //   0: pure vector (no Kind::Glyph)
    //   1: direct Kind::Glyph child
    //   2: outer vector layer containing a nested child layer with Kind::Glyph (plan index 3)
    let build_scene = |alpha: f32| {
        vec![
            Instance::begin_layer(
                [10.0, 10.0, 40.0, 40.0],
                NO_CLIP,
                LayerSpec { opacity: alpha, ..Default::default() },
            ),
            rect_inst([10.0, 10.0, 40.0, 40.0], [0.2, 0.6, 0.9, 1.0]),
            Instance::end_layer(),
            Instance::begin_layer(
                [70.0, 10.0, 40.0, 40.0],
                NO_CLIP,
                LayerSpec { opacity: alpha, ..Default::default() },
            ),
            glyph_inst([74.0, 14.0, 16.0, 16.0]),
            Instance::end_layer(),
            Instance::begin_layer(
                [130.0, 10.0, 60.0, 40.0],
                NO_CLIP,
                LayerSpec { opacity: alpha, ..Default::default() },
            ),
            rect_inst([130.0, 10.0, 60.0, 40.0], [0.1, 0.2, 0.3, 1.0]),
            Instance::begin_layer(
                [136.0, 14.0, 24.0, 24.0],
                NO_CLIP,
                LayerSpec { opacity: 0.7, ..Default::default() },
            ),
            glyph_inst([138.0, 16.0, 12.0, 12.0]),
            Instance::end_layer(),
            Instance::end_layer(),
        ]
    };

    // Frame 1: seed and confirm all offscreen targets.
    let frame1 = build_scene(0.5);
    renderer.prepare(&device, &queue, &mut atlas, &frame1, size);
    let mut enc = device.create_command_encoder(&Default::default());
    renderer.draw(&mut enc, &target.view, [0.0; 4]);
    renderer.submit(&queue, enc);

    assert_eq!(renderer.layers_fx().targets[0].as_ref().unwrap().rendered_sig.unwrap().atlas_gen, 0);
    assert_ne!(renderer.layers_fx().targets[1].as_ref().unwrap().rendered_sig.unwrap().atlas_gen, 0);
    assert_ne!(renderer.layers_fx().targets[2].as_ref().unwrap().rendered_sig.unwrap().atlas_gen, 0);

    // Bump global glyph atlas content generation (e.g. an unrelated hover tooltip rasterized a glyph).
    renderer.layers.bump_atlas_content_gen();

    // Frame 2 (kept-layer fast path: identical scene): glyph-free layer 0 stays skipped;
    // direct-glyph layer 1 and nested-glyph parent layer 2 both invalidate and re-render.
    renderer.prepare(&device, &queue, &mut atlas, &frame1, size);
    assert!(
        renderer.layers_fx().targets[0].as_ref().unwrap().skip_render,
        "kept-layer fast path must keep glyph-free layer skipped after atlas bump",
    );
    assert!(
        !renderer.layers_fx().targets[1].as_ref().unwrap().skip_render,
        "kept-layer fast path must invalidate direct glyph layer after atlas bump",
    );
    assert!(
        !renderer.layers_fx().targets[2].as_ref().unwrap().skip_render,
        "kept-layer fast path must invalidate parent of nested glyph layer after atlas bump",
    );
    let mut enc = device.create_command_encoder(&Default::default());
    renderer.draw(&mut enc, &target.view, [0.0; 4]);
    renderer.submit(&queue, enc);

    // Frame 3: re-seed live `rendered_sig` on layers 1 & 2 at the new atlas generation.
    let frame3 = build_scene(0.75);
    renderer.prepare(&device, &queue, &mut atlas, &frame3, size);
    let mut enc = device.create_command_encoder(&Default::default());
    renderer.draw(&mut enc, &target.view, [0.0; 4]);
    renderer.submit(&queue, enc);
    assert_eq!(renderer.layers_fx().targets[0].as_ref().unwrap().rendered_sig.unwrap().atlas_gen, 0);
    assert_ne!(renderer.layers_fx().targets[1].as_ref().unwrap().rendered_sig.unwrap().atlas_gen, 0);
    assert_ne!(renderer.layers_fx().targets[2].as_ref().unwrap().rendered_sig.unwrap().atlas_gen, 0);

    // Frame 4: bump atlas generation and mutate layer opacity so full `update_layer_render_reuse`
    // runs against live `Some(sig)` targets (glyph-free stays skipped; glyph-bearing invalidates).
    renderer.layers.bump_atlas_content_gen();
    let frame4 = build_scene(0.85);
    renderer.prepare(&device, &queue, &mut atlas, &frame4, size);
    assert!(
        renderer.layers_fx().targets[0].as_ref().unwrap().skip_render,
        "update_layer_render_reuse must keep glyph-free layer skipped after atlas bump",
    );
    assert!(
        !renderer.layers_fx().targets[1].as_ref().unwrap().skip_render,
        "update_layer_render_reuse must invalidate direct glyph layer after atlas bump",
    );
    assert!(
        !renderer.layers_fx().targets[2].as_ref().unwrap().skip_render,
        "update_layer_render_reuse must invalidate parent of nested glyph layer after atlas bump",
    );
}

fn iso_layer(x: f32, fill: [f32; 4]) -> [Instance; 3] {
    [
        Instance::begin_layer(
            [x, 10.0, 40.0, 40.0],
            [x, 10.0, x + 40.0, 50.0],
            LayerSpec { opacity: 0.6, ..Default::default() },
        ),
        rect_inst([x + 4.0, 14.0, 20.0, 20.0], fill),
        Instance::end_layer(),
    ]
}

#[test]
fn empty_per_rect_runs_skip_layers_while_none_or_short_runs_fail_closed() {
    use std::sync::Arc;
    use std::sync::atomic::Ordering;
    use crate::KeptDraw;

    crate::install_fx_bootstrap();
    let Some((device, queue)) = test_device_and_queue() else {
        return;
    };
    let size = (256u32, 128u32);
    let clear = [0.0; 4];
    let mut renderer = Renderer::new(&device, OFFSCREEN_FORMAT);
    renderer.set_host_hooks(Some(Arc::new(LiveHostHooks)));
    let target = Offscreen::new(&device, size.0, size.1);
    let mut atlas = rune_text::Atlas::new();

    // Layer far from the synthetic `[0, 0, 1, 1]` corner pixel.
    let make_scene = |fill: [f32; 4]| {
        vec![
            Instance::begin_layer(
                [100.0, 40.0, 40.0, 40.0],
                [100.0, 40.0, 140.0, 80.0],
                LayerSpec { opacity: 0.5, ..Default::default() },
            ),
            rect_inst([104.0, 44.0, 20.0, 20.0], fill),
            Instance::end_layer(),
        ]
    };
    let scene0 = make_scene([0.9, 0.2, 0.2, 1.0]);
    for _ in 0..2 {
        renderer.prepare(&device, &queue, &mut atlas, &scene0, size);
        renderer.arm_damage_culled(&device, &queue, &scene0, &[[0, 0, 1, 1]], clear, size, OFFSCREEN_FORMAT, false);
        let mut enc = device.create_command_encoder(&Default::default());
        renderer.draw(&mut enc, &target.view, clear);
        assert_eq!(renderer.damage_drawn(), Ok(KeptDraw::Whole));
        renderer.submit(&queue, enc);
    }

    // `cycle_leaves_layers` predicate across `None`, outer-empty, short, and exact-length `Runs`.
    renderer.arm_damage_culled(&device, &queue, &scene0, &[[0, 0, 1, 1]], clear, size, OFFSCREEN_FORMAT, false);
    assert!(!renderer.cycle_leaves_layers(), "non-loop arm must not skip prepare_layers");
    {
        let mut d = renderer.lock_damage();
        let runs = d.runs.as_ref().expect("culled runs");
        assert_eq!(runs.len(), 1);
        assert!(runs[0].is_empty());
        assert!(!d.layers_reached);
        d.loop_armed = true;
    }
    assert!(renderer.cycle_leaves_layers(), "Some(vec![vec![]]) covering 1 armed rect leaves layers untouched");
    renderer.lock_damage().runs = None;
    assert!(!renderer.cycle_leaves_layers(), "None runs must fail closed");
    renderer.lock_damage().runs = Some(Arc::new(Vec::new()));
    assert!(!renderer.cycle_leaves_layers(), "outer-empty Some(vec![]) falls back to unculled and must fail closed");
    {
        let mut d = renderer.lock_damage();
        d.armed = vec![[0, 0, 1, 1], [4, 0, 1, 1]];
        d.runs = Some(Arc::new(vec![Vec::new()]));
    }
    assert!(!renderer.cycle_leaves_layers(), "short Runs missing tail rect must fail closed");
    renderer.lock_damage().runs = Some(Arc::new(vec![Vec::new(), Vec::new()]));
    assert!(renderer.cycle_leaves_layers(), "Runs matching armed rect count with empty inner slices succeeds");
    renderer.lock_damage().layers_reached = true;
    assert!(!renderer.cycle_leaves_layers(), "layers_reached must fail closed");
    renderer.disarm_damage();
    assert!(!renderer.cycle_leaves_layers(), "disarmed state must return false");

    // Dirty layer + disjoint `[[0, 0, 1, 1]]` with `Some(vec![vec![]])` skips `encode_layers`.
    let scene1 = make_scene([0.2, 0.9, 0.2, 1.0]);
    renderer.prepare(&device, &queue, &mut atlas, &scene1, size);
    assert_eq!(renderer.layer_stats().extra_passes, 1);
    renderer.arm_damage_culled(&device, &queue, &scene1, &[[0, 0, 1, 1]], clear, size, OFFSCREEN_FORMAT, false);
    let before = renderer.layer_encode_passes.load(Ordering::Relaxed);
    let mut enc = device.create_command_encoder(&Default::default());
    assert!(renderer.draw_armed(&mut enc, &target.view));
    assert!(matches!(renderer.damage_drawn(), Ok(KeptDraw::Partial | KeptDraw::PartialWholePresent)));
    assert_eq!(renderer.layer_encode_passes.load(Ordering::Relaxed), before, "empty per-rect runs skip layer encode");
    renderer.submit(&queue, enc);

    // Outer-empty `Some(vec![])` falls back to unculled `draw_layer_range` and must still encode overlapping layer.
    renderer.arm_damage_culled(&device, &queue, &scene1, &[[100, 40, 40, 40]], clear, size, OFFSCREEN_FORMAT, false);
    {
        let mut d = renderer.lock_damage();
        d.runs = Some(Arc::new(Vec::new()));
        d.layers_reached = false;
    }
    let before_empty = renderer.layer_encode_passes.load(Ordering::Relaxed);
    let mut enc_empty = device.create_command_encoder(&Default::default());
    assert!(renderer.draw_armed(&mut enc_empty, &target.view));
    assert!(matches!(renderer.damage_drawn(), Ok(KeptDraw::Partial | KeptDraw::PartialWholePresent)));
    assert_eq!(renderer.layer_encode_passes.load(Ordering::Relaxed), before_empty + 1, "outer-empty Runs must still encode");
    renderer.submit(&queue, enc_empty);
}

#[test]
fn unconfirmed_extra_passes_drops_to_zero_after_submit_while_preserving_layer_stats() {
    crate::install_fx_bootstrap();
    let Some((device, queue)) = test_device_and_queue() else {
        return;
    };
    let size = (128u32, 64u32);
    let mut renderer = Renderer::new(&device, OFFSCREEN_FORMAT);
    renderer.set_host_hooks(Some(std::sync::Arc::new(LiveHostHooks)));
    renderer.set_cache_budget(16 * 1024 * 1024);
    let target = Offscreen::new(&device, size.0, size.1);
    let mut atlas = rune_text::Atlas::new();

    let scene = vec![
        Instance::begin_layer([8.0, 8.0, 40.0, 40.0], NO_CLIP, LayerSpec { opacity: 0.5, ..Default::default() }),
        glyph_inst([12.0, 12.0, 16.0, 16.0]),
        Instance::end_layer(),
    ];
    renderer.prepare(&device, &queue, &mut atlas, &scene, size);
    assert_eq!(renderer.layer_stats().extra_passes, 1);
    assert_eq!(crate::layers::rest::unconfirmed_extra_passes(&renderer), 1);

    let mut enc = device.create_command_encoder(&Default::default());
    renderer.draw(&mut enc, &target.view, [0.0; 4]);
    assert_eq!(crate::layers::rest::unconfirmed_extra_passes(&renderer), 1, "unsubmitted encoder stays unconfirmed");

    renderer.submit(&queue, enc);
    assert_eq!(renderer.layer_stats().extra_passes, 1, "layer_stats preserves just-rendered frame count");
    assert_eq!(crate::layers::rest::unconfirmed_extra_passes(&renderer), 0, "confirmed target clears pre-prepare gate");

    renderer.set_host_hooks(None);
    assert_eq!(crate::layers::rest::unconfirmed_extra_passes(&renderer), 1, "detached renderer fails closed");
    renderer.set_host_hooks(Some(std::sync::Arc::new(LiveHostHooks)));
    assert_eq!(crate::layers::rest::unconfirmed_extra_passes(&renderer), 0);

    renderer.layers.bump_atlas_content_gen();
    assert_eq!(crate::layers::rest::unconfirmed_extra_passes(&renderer), 1, "atlas bump fails closed");

    renderer.prepare(&device, &queue, &mut atlas, &scene, size);
    let mut enc2 = device.create_command_encoder(&Default::default());
    renderer.draw(&mut enc2, &target.view, [0.0; 4]);
    renderer.submit(&queue, enc2);
    assert_eq!(crate::layers::rest::unconfirmed_extra_passes(&renderer), 0);

    renderer.layers_fx_mut().targets[0].as_mut().unwrap().encode_sync.invalidate();
    assert_eq!(crate::layers::rest::unconfirmed_extra_passes(&renderer), 1, "invalidated encode_sync fails closed");

    renderer.prepare(&device, &queue, &mut atlas, &scene, size);
    let mut enc3 = device.create_command_encoder(&Default::default());
    renderer.draw(&mut enc3, &target.view, [0.0; 4]);
    renderer.submit(&queue, enc3);
    renderer.layers_fx_mut().targets[0].as_mut().unwrap().rendered_sig = None;
    assert_eq!(crate::layers::rest::unconfirmed_extra_passes(&renderer), 1, "missing rendered_sig fails closed");

    // Cold `Disposition::Render { cache: Some(_) }` must remain counted until next prepare promotes it.
    let mut cached_begin = Instance::begin_layer([8.0, 8.0, 40.0, 40.0], NO_CLIP, LayerSpec::default());
    cached_begin.params[3] = 1.0;
    cached_begin.radii = crate::pack_u64_f32(99);
    cached_begin.uv = crate::pack_u64_f32(1);
    let cached_scene = vec![cached_begin, rect_inst([10.0, 10.0, 20.0, 20.0], [1.0, 0.0, 0.0, 1.0]), Instance::end_layer()];
    renderer.prepare(&device, &queue, &mut atlas, &cached_scene, size);
    let mut enc4 = device.create_command_encoder(&Default::default());
    renderer.draw(&mut enc4, &target.view, [0.0; 4]);
    renderer.submit(&queue, enc4);
    assert_eq!(renderer.layer_stats().extra_passes, 1);
    assert_eq!(crate::layers::rest::unconfirmed_extra_passes(&renderer), 1);
}

#[test]
fn touched_frame_keeps_unchanged_render_sibling_and_fails_closed_on_mutation() {
    crate::install_fx_bootstrap();
    let Some((device, queue)) = test_device_and_queue() else {
        return;
    };
    crate::layers::register_layer_effects();
    let size = (256u32, 128u32);
    let mut renderer = Renderer::new(&device, OFFSCREEN_FORMAT);
    renderer.set_host_hooks(Some(std::sync::Arc::new(LiveHostHooks)));
    let target = Offscreen::new(&device, size.0, size.1);
    let mut atlas = rune_text::Atlas::new();

    let mut scene = vec![
        Instance::begin_layer([0.0, 0.0, 256.0, 128.0], [0.0, 0.0, 256.0, 128.0], LayerSpec::default()),
        rect_inst([4.0, 4.0, 16.0, 16.0], [0.2, 0.2, 0.2, 1.0]),
        Instance::begin_layer([40.0, 10.0, 40.0, 40.0], [40.0, 10.0, 80.0, 50.0], LayerSpec { opacity: 0.6, ..Default::default() }),
        rect_inst([44.0, 14.0, 20.0, 20.0], [0.9, 0.3, 0.2, 1.0]),
        Instance::end_layer(),
        Instance::end_layer(),
    ];
    renderer.next_instances(1, None, &scene);
    renderer.prepare_ui(&device, &queue, &mut atlas, &scene, size);
    let mut enc1 = device.create_command_encoder(&Default::default());
    renderer.draw(&mut enc1, &target.view, [0.0; 4]);
    renderer.submit(&queue, enc1);
    let prepares1 = renderer.layers_fx().prepares;

    // Mutate only the earlier sibling inside the inline wrapper: trailing Render layer stays kept.
    scene[1].fill = [0.2, 0.8, 0.2, 1.0];
    renderer.next_instances(2, None, &scene);
    renderer.prepare_ui(&device, &queue, &mut atlas, &scene, size);
    assert_eq!(renderer.layers_fx().prepares, prepares1, "unchanged trailing Render sibling must reuse plan");
    assert!(renderer.layers_fx().targets[1].as_ref().unwrap().skip_render);
    assert_eq!(renderer.layer_stats().extra_passes, 0);
    let mut enc2 = device.create_command_encoder(&Default::default());
    renderer.draw(&mut enc2, &target.view, [0.0; 4]);
    renderer.submit(&queue, enc2);

    // Mutate child inside the Render layer: fails closed to full prepare.
    scene[3].fill = [0.1, 0.1, 0.9, 1.0];
    renderer.next_instances(3, None, &scene);
    renderer.prepare_ui(&device, &queue, &mut atlas, &scene, size);
    assert_eq!(renderer.layers_fx().prepares, prepares1 + 1, "mutated Render child must fail closed");
    assert!(!renderer.layers_fx().targets[1].as_ref().unwrap().skip_render);
    let mut enc3 = device.create_command_encoder(&Default::default());
    renderer.draw(&mut enc3, &target.view, [0.0; 4]);
    renderer.submit(&queue, enc3);

    // Mutate opening marker opacity: fails closed to full prepare.
    scene[2].fill[3] = 0.4;
    renderer.next_instances(4, None, &scene);
    renderer.prepare_ui(&device, &queue, &mut atlas, &scene, size);
    assert_eq!(renderer.layers_fx().prepares, prepares1 + 2, "mutated Render opacity must fail closed");
}

#[test]
fn ordinal_shift_salvages_confirmed_targets_without_double_claiming_duplicates() {
    crate::install_fx_bootstrap();
    let Some((device, queue)) = test_device_and_queue() else {
        return;
    };
    let size = (256u32, 128u32);
    let mut renderer = Renderer::new(&device, OFFSCREEN_FORMAT);
    renderer.set_host_hooks(Some(std::sync::Arc::new(LiveHostHooks)));
    let target = Offscreen::new(&device, size.0, size.1);
    let mut atlas = rune_text::Atlas::new();

    let layer_h = iso_layer(130.0, [0.2, 0.3, 0.9, 1.0]);
    let layer_a = iso_layer(10.0, [0.9, 0.2, 0.2, 1.0]);
    let layer_b = iso_layer(70.0, [0.2, 0.8, 0.3, 1.0]);
    let join = |parts: &[[Instance; 3]]| -> Vec<Instance> {
        parts.iter().flat_map(|p| p.iter().copied()).collect()
    };

    // Frame 1: seed `[A, B]`.
    renderer.prepare(&device, &queue, &mut atlas, &join(&[layer_a, layer_b]), size);
    let mut enc1 = device.create_command_encoder(&Default::default());
    renderer.draw(&mut enc1, &target.view, [0.0; 4]);
    renderer.submit(&queue, enc1);
    let id_a = renderer.layers_fx().targets[0].as_ref().unwrap().identity;
    let id_b = renderer.layers_fx().targets[1].as_ref().unwrap().identity;

    // Frame 2 (+1 shift): `[H, A, B]` salvages both `A` and `B` into slots 1 and 2.
    renderer.prepare(&device, &queue, &mut atlas, &join(&[layer_h, layer_a, layer_b]), size);
    assert_eq!(renderer.layer_stats().extra_passes, 1);
    {
        let ts = &renderer.layers_fx().targets;
        assert!(!ts[0].as_ref().unwrap().skip_render);
        assert!(ts[1].as_ref().unwrap().skip_render);
        assert!(ts[2].as_ref().unwrap().skip_render);
        assert_eq!(ts[1].as_ref().unwrap().identity, id_a);
        assert_eq!(ts[2].as_ref().unwrap().identity, id_b);
    }
    let mut enc2 = device.create_command_encoder(&Default::default());
    renderer.draw(&mut enc2, &target.view, [0.0; 4]);
    renderer.submit(&queue, enc2);

    // Frame 3 (-1 shift): `[A, B]` salvages `A` from slot 1 into slot 0 (slot 2 was parked on shrink).
    renderer.prepare(&device, &queue, &mut atlas, &join(&[layer_a, layer_b]), size);
    assert_eq!(renderer.layer_stats().extra_passes, 1);
    assert!(renderer.layers_fx().targets[0].as_ref().unwrap().skip_render);
    assert!(!renderer.layers_fx().targets[1].as_ref().unwrap().skip_render);
    assert_eq!(renderer.layers_fx().targets[0].as_ref().unwrap().identity, id_a);
    let mut enc3 = device.create_command_encoder(&Default::default());
    renderer.draw(&mut enc3, &target.view, [0.0; 4]);
    renderer.submit(&queue, enc3);
    let id_a_cur = renderer.layers_fx().targets[0].as_ref().unwrap().identity;

    // Frame 4 (duplicate signatures): `[H, A, A]` claims `id_a_cur` once without aliasing slot 2.
    renderer.prepare(&device, &queue, &mut atlas, &join(&[layer_h, layer_a, layer_a]), size);
    assert_eq!(renderer.layer_stats().extra_passes, 2);
    let ts = &renderer.layers_fx().targets;
    let (id0, id1, id2) = (
        ts[0].as_ref().unwrap().identity,
        ts[1].as_ref().unwrap().identity,
        ts[2].as_ref().unwrap().identity,
    );
    assert!(id0 != id1 && id1 != id2 && id0 != id2, "salvage must assign 3 distinct targets");
    assert_eq!(id1, id_a_cur);
    assert!(!ts[0].as_ref().unwrap().skip_render);
    assert!(ts[1].as_ref().unwrap().skip_render);
    assert!(!ts[2].as_ref().unwrap().skip_render);
}

#[test]
fn salvaged_parent_invalidates_displaced_target_in_ancestor_skipped_child() {
    use std::sync::atomic::Ordering;

    crate::install_fx_bootstrap();
    let Some((device, queue)) = test_device_and_queue() else {
        return;
    };
    crate::layers::register_layer_effects();
    let size = (256u32, 128u32);
    let mut renderer = Renderer::new(&device, OFFSCREEN_FORMAT);
    renderer.set_host_hooks(Some(std::sync::Arc::new(LiveHostHooks)));
    let target = Offscreen::new(&device, size.0, size.1);
    let mut atlas = rune_text::Atlas::new();

    // All three layers share the 64x64 bucket: `H` and `C` are distinct glyph-free layers, while
    // `P` carries a glyph and nests `C`.
    let layer_h = iso_layer(10.0, [0.9, 0.1, 0.1, 1.0]);
    let scene_pc = vec![
        Instance::begin_layer(
            [70.0, 10.0, 40.0, 40.0],
            [70.0, 10.0, 110.0, 50.0],
            LayerSpec { opacity: 0.6, ..Default::default() },
        ),
        glyph_inst([74.0, 14.0, 16.0, 16.0]),
        Instance::begin_layer(
            [70.0, 10.0, 24.0, 24.0],
            [70.0, 10.0, 94.0, 34.0],
            LayerSpec { opacity: 0.5, ..Default::default() },
        ),
        rect_inst([72.0, 12.0, 12.0, 12.0], [0.1, 0.85, 0.2, 1.0]),
        Instance::end_layer(),
        Instance::end_layer(),
    ];
    let mut scene_hpc = layer_h.to_vec();
    scene_hpc.extend_from_slice(&scene_pc);

    // Frame 1: seed and confirm `[H, P, C]`.
    renderer.next_instances(1, None, &scene_hpc);
    renderer.prepare_ui(&device, &queue, &mut atlas, &scene_hpc, size);
    let mut enc1 = device.create_command_encoder(&Default::default());
    renderer.draw(&mut enc1, &target.view, [0.0; 4]);
    renderer.submit(&queue, enc1);
    let (id_h, id_p) = {
        let ts = &renderer.layers_fx().targets;
        let t_h = ts[0].as_ref().unwrap();
        let t_p = ts[1].as_ref().unwrap();
        let t_c = ts[2].as_ref().unwrap();
        assert_eq!(t_h.rendered_sig.unwrap().atlas_gen, 0);
        assert_ne!(t_p.rendered_sig.unwrap().atlas_gen, 0);
        assert_eq!(t_c.rendered_sig.unwrap().atlas_gen, 0);
        (t_h.identity, t_p.identity)
    };

    // Frame 2: remove `H` -> `[P, C]`. `P` salvages `id_p` into slot 0, displacing `id_h` into
    // slot 1 (`C`, ancestor-skipped). `id_h`'s stale `rendered_sig` must be invalidated so `C`
    // cannot inherit `H`'s texture later.
    renderer.next_instances(2, None, &scene_pc);
    renderer.prepare_ui(&device, &queue, &mut atlas, &scene_pc, size);
    assert_eq!(renderer.layer_stats().extra_passes, 0);
    {
        let ts = &renderer.layers_fx().targets;
        let t_p = ts[0].as_ref().unwrap();
        let t_c = ts[1].as_ref().unwrap();
        assert_eq!(t_p.identity, id_p);
        assert!(t_p.skip_render);
        assert_eq!(t_c.identity, id_h);
        assert!(t_c.skip_render);
        assert!(t_c.rendered_sig.is_none(), "displaced ancestor-skipped target must clear rendered_sig");
        assert!(!t_c.encode_sync.is_confirmed(), "displaced ancestor-skipped target must invalidate encode_sync");
    }
    let mut enc2 = device.create_command_encoder(&Default::default());
    renderer.draw(&mut enc2, &target.view, [0.0; 4]);
    renderer.submit(&queue, enc2);
    let prepares2 = renderer.layers_fx().prepares;

    // Frame 3: bump glyph atlas generation on the kept-layer fast path. `P` re-renders, and `C`
    // must also re-render rather than serving `H`'s old glyph-free texture.
    renderer.layers.bump_atlas_content_gen();
    renderer.next_instances(3, None, &scene_pc);
    renderer.prepare_ui(&device, &queue, &mut atlas, &scene_pc, size);
    assert_eq!(renderer.layers_fx().prepares, prepares2, "unchanged layout stays on kept-layer fast path");
    assert_eq!(renderer.layer_stats().extra_passes, 2);
    assert!(!renderer.layers_fx().targets[0].as_ref().unwrap().skip_render);
    assert!(!renderer.layers_fx().targets[1].as_ref().unwrap().skip_render, "C must not reuse H's texture");
    let before = renderer.layer_encode_passes.load(Ordering::Relaxed);
    let mut enc3 = device.create_command_encoder(&Default::default());
    renderer.draw(&mut enc3, &target.view, [0.0; 4]);
    renderer.submit(&queue, enc3);
    assert_eq!(renderer.layer_encode_passes.load(Ordering::Relaxed), before + 2);
}

#[test]
fn spatial_chain_mask_and_slot_gen_hash_contract() {
    use super::spatial;
    use crate::{MAX_SPATIAL_NODES, SpatialNode};

    let with_parent = |p: u32| SpatialNode { meta: p << 8, ..SpatialNode::IDENTITY };
    let nodes = [
        SpatialNode::IDENTITY,
        with_parent(2),
        with_parent(3),
        with_parent(4),
        with_parent(5),
        SpatialNode::IDENTITY,
    ];
    let mut mask = spatial::EMPTY_MASK;
    assert!(spatial::record_chain(0, &nodes, &mut mask));
    assert!(spatial::is_empty(&mask));
    // 4-hop cutoff records 1, 2, 3, 4 (excludes 5).
    assert!(spatial::record_chain(1, &nodes, &mut mask));
    assert_eq!(mask, [(1 << 1) | (1 << 2) | (1 << 3) | (1 << 4), 0, 0, 0]);
    // Starting from already-set slot 2 still walks 4 hops and reaches 5.
    assert!(spatial::record_chain(2, &nodes, &mut mask));
    assert_eq!(mask, [(1 << 1) | (1 << 2) | (1 << 3) | (1 << 4) | (1 << 5), 0, 0, 0]);
    // Out-of-range sid and out-of-range fade_parent fail closed.
    assert!(!spatial::record_chain(6, &nodes, &mut [0; 4]));
    assert!(!spatial::record_chain(MAX_SPATIAL_NODES as u16, &nodes, &mut [0; 4]));
    let dangling = [SpatialNode::IDENTITY, with_parent(2)];
    assert!(!spatial::record_chain(1, &dangling, &mut [0; 4]));
    // Cycles terminate within 4 hops.
    let cyclic = [SpatialNode::IDENTITY, with_parent(2), with_parent(1)];
    let mut cyc_mask = spatial::EMPTY_MASK;
    assert!(spatial::record_chain(1, &cyclic, &mut cyc_mask));
    assert_eq!(cyc_mask, [(1 << 1) | (1 << 2), 0, 0, 0]);
    // Slot 255 lands in word 3 bit 63.
    let full = [SpatialNode::IDENTITY; MAX_SPATIAL_NODES];
    let mut hi_mask = spatial::EMPTY_MASK;
    assert!(spatial::record_chain(255, &full, &mut hi_mask));
    assert_eq!(hi_mask, [0, 0, 0, 1u64 << 63]);

    let mut gens = [1u32; MAX_SPATIAL_NODES];
    assert_eq!(spatial::hash_slot_gens(&spatial::EMPTY_MASK, &gens), 0);
    let h0 = spatial::hash_slot_gens(&hi_mask, &gens);
    assert_ne!(h0, 0);
    gens[10] = 9;
    assert_eq!(spatial::hash_slot_gens(&hi_mask, &gens), h0);
    gens[255] = 2;
    assert_ne!(spatial::hash_slot_gens(&hi_mask, &gens), h0);

    let (mut a1, mut a2, mut b1, mut b2) = (1u64, 2u64, 1u64, 2u64);
    spatial::mix_and_hash(0, &hi_mask, &full, &gens, &mut a1, &mut a2);
    spatial::mix_and_hash(255, &hi_mask, &full, &gens, &mut b1, &mut b2);
    assert_ne!((a1, a2), (b1, b2));
}

#[test]
fn spatial_id_layer_reuses_unchanged_and_invalidates_on_slot_chain_or_shrink() {
    use std::sync::atomic::Ordering;
    use crate::SpatialNode;

    crate::install_fx_bootstrap();
    let Some((device, queue)) = test_device_and_queue() else {
        return;
    };
    crate::layers::register_layer_effects();
    let size = (256u32, 128u32);
    let mut renderer = Renderer::new(&device, OFFSCREEN_FORMAT);
    renderer.set_host_hooks(Some(std::sync::Arc::new(LiveHostHooks)));
    let target = Offscreen::new(&device, size.0, size.1);
    let mut atlas = rune_text::Atlas::new();
    let draw_submit = |r: &mut Renderer| {
        let mut enc = device.create_command_encoder(&Default::default());
        r.draw(&mut enc, &target.view, [0.0; 4]);
        r.submit(&queue, enc);
    };
    let spatial_iso = |x: f32, sid: u16| [
        Instance::begin_layer([x, 10.0, 40.0, 40.0], [x, 10.0, x + 40.0, 50.0], LayerSpec { opacity: 0.6, ..Default::default() }),
        rect_inst([x + 4.0, 14.0, 20.0, 20.0], [0.9, 0.3, 0.2, 1.0]).with_spatial_id(sid),
        Instance::end_layer(),
    ];
    let mut scene = vec![
        Instance::begin_layer([0.0, 0.0, 256.0, 128.0], [0.0, 0.0, 256.0, 128.0], LayerSpec::default()),
        rect_inst([4.0, 4.0, 16.0, 16.0], [0.2, 0.2, 0.2, 1.0]),
    ];
    scene.extend_from_slice(&spatial_iso(40.0, 1));
    scene.extend_from_slice(&spatial_iso(90.0, 2));
    scene.extend_from_slice(&spatial_iso(140.0, 3));
    scene.push(Instance::end_layer());
    let mut nodes = [
        SpatialNode::IDENTITY,
        SpatialNode { offset: [10.0, 0.0], ..SpatialNode::IDENTITY },
        SpatialNode { offset: [5.0, 0.0], ..SpatialNode::IDENTITY },
        SpatialNode { offset: [10.0, 0.0], meta: 1u32 << 8, ..SpatialNode::IDENTITY },
    ];

    // Frame 1: seed targets 1 (sid 1), 2 (sid 2), and 3 (sid 3 -> fade_parent 1).
    renderer.set_spatial_nodes(&nodes);
    renderer.next_instances(1, None, &scene);
    renderer.prepare_ui(&device, &queue, &mut atlas, &scene, size);
    draw_submit(&mut renderer);
    {
        let ts = &renderer.layers_fx().targets;
        assert_ne!(ts[1].as_ref().unwrap().rendered_sig.unwrap().spatial_hash, 0);
        assert_eq!(ts[1].as_ref().unwrap().rendered_spatial_mask, [1 << 1, 0, 0, 0]);
        assert_eq!(ts[2].as_ref().unwrap().rendered_spatial_mask, [1 << 2, 0, 0, 0]);
        assert_eq!(ts[3].as_ref().unwrap().rendered_spatial_mask, [(1 << 3) | (1 << 1), 0, 0, 0]);
    }
    assert_eq!(crate::layers::rest::unconfirmed_extra_passes(&renderer), 0);
    let prepares1 = renderer.layers_fx().prepares;

    // Frame 2: stationary spatial table + touched sibling keeps plan and skips all 3 layers.
    scene[1].fill = [0.2, 0.8, 0.2, 1.0];
    renderer.next_instances(2, None, &scene);
    renderer.prepare_ui(&device, &queue, &mut atlas, &scene, size);
    assert_eq!(renderer.layers_fx().prepares, prepares1);
    assert_eq!(renderer.layer_stats().extra_passes, 0);
    for idx in 1..=3 {
        assert!(renderer.layers_fx().targets[idx].as_ref().unwrap().skip_render);
    }
    let before = renderer.layer_encode_passes.load(Ordering::Relaxed);
    draw_submit(&mut renderer);
    assert_eq!(renderer.layer_encode_passes.load(Ordering::Relaxed), before);

    // Frame 3: mutating sid 2 while all 3 targets have `skip_render == true` is flagged before
    // prepare by `unconfirmed_extra_passes`, and kept-layer sync invalidates/re-seeds only target 2.
    nodes[2].offset = [20.0, 0.0];
    renderer.set_spatial_nodes(&nodes);
    assert_eq!(renderer.layer_stats().extra_passes, 0, "layer_stats reflects last prepared frame");
    assert_eq!(crate::layers::rest::unconfirmed_extra_passes(&renderer), 1);
    renderer.next_instances(3, None, &scene);
    renderer.prepare_ui(&device, &queue, &mut atlas, &scene, size);
    assert_eq!(renderer.layers_fx().prepares, prepares1);
    assert!(renderer.layers_fx().targets[1].as_ref().unwrap().skip_render);
    assert!(!renderer.layers_fx().targets[2].as_ref().unwrap().skip_render);
    assert!(renderer.layers_fx().targets[2].as_ref().unwrap().rendered_sig.is_some());
    assert!(!renderer.layers_fx().targets[2].as_ref().unwrap().encode_sync.is_confirmed());
    assert!(renderer.layers_fx().targets[3].as_ref().unwrap().skip_render);
    assert_eq!(renderer.layer_stats().extra_passes, 1);
    assert_eq!(crate::layers::rest::unconfirmed_extra_passes(&renderer), 1);

    // Frame 4 (aborted/unsubmitted frame 3): target 2 must stay unskipped until drawn & submitted.
    renderer.next_instances(4, None, &scene);
    renderer.prepare_ui(&device, &queue, &mut atlas, &scene, size);
    assert_eq!(renderer.layers_fx().prepares, prepares1);
    assert!(!renderer.layers_fx().targets[2].as_ref().unwrap().skip_render);
    assert_eq!(crate::layers::rest::unconfirmed_extra_passes(&renderer), 1);
    draw_submit(&mut renderer);
    assert_eq!(crate::layers::rest::unconfirmed_extra_passes(&renderer), 0);

    // Frame 5: immediately stationary after scrolling with unchanged instances (0 sibling edits)
    // recovers `skip_render == true` on target 2 without forcing a re-plan.
    renderer.next_instances(5, None, &scene);
    renderer.prepare_ui(&device, &queue, &mut atlas, &scene, size);
    assert_eq!(renderer.layers_fx().prepares, prepares1);
    assert_eq!(renderer.layer_stats().extra_passes, 0);
    for idx in 1..=3 {
        assert!(renderer.layers_fx().targets[idx].as_ref().unwrap().skip_render);
    }
    let before_recover = renderer.layer_encode_passes.load(Ordering::Relaxed);
    draw_submit(&mut renderer);
    assert_eq!(renderer.layer_encode_passes.load(Ordering::Relaxed), before_recover);

    // Frame 6: mutating sid 1 while skipped flags both target 1 and child target 3 (fade_parent = 1)
    // pre-prepare, leaves target 2 skipped, and recovers reuse on the next stationary frame.
    nodes[1].offset = [14.0, 0.0];
    renderer.set_spatial_nodes(&nodes);
    assert_eq!(crate::layers::rest::unconfirmed_extra_passes(&renderer), 2);
    renderer.next_instances(6, None, &scene);
    renderer.prepare_ui(&device, &queue, &mut atlas, &scene, size);
    assert_eq!(renderer.layers_fx().prepares, prepares1);
    assert!(!renderer.layers_fx().targets[1].as_ref().unwrap().skip_render);
    assert!(renderer.layers_fx().targets[2].as_ref().unwrap().skip_render);
    assert!(!renderer.layers_fx().targets[3].as_ref().unwrap().skip_render);
    assert_eq!(renderer.layer_stats().extra_passes, 2);
    draw_submit(&mut renderer);
    assert_eq!(crate::layers::rest::unconfirmed_extra_passes(&renderer), 0);

    // Frame 7: stationary after parent-chain scroll recovers all 3 `skip_render == true`.
    renderer.next_instances(7, None, &scene);
    renderer.prepare_ui(&device, &queue, &mut atlas, &scene, size);
    assert_eq!(renderer.layers_fx().prepares, prepares1);
    assert_eq!(renderer.layer_stats().extra_passes, 0);
    for idx in 1..=3 {
        assert!(renderer.layers_fx().targets[idx].as_ref().unwrap().skip_render);
    }

    // Frame 8: shrink via `set_spatial_nodes(&[])` flags all 3 skipped targets and fails closed.
    renderer.set_spatial_nodes(&[]);
    assert_eq!(crate::layers::rest::unconfirmed_extra_passes(&renderer), 3);
    renderer.next_instances(8, None, &scene);
    renderer.prepare_ui(&device, &queue, &mut atlas, &scene, size);
    for idx in 1..=3 {
        assert!(!renderer.layers_fx().targets[idx].as_ref().unwrap().skip_render);
        assert!(renderer.layers_fx().targets[idx].as_ref().unwrap().rendered_sig.is_none());
    }

    // Frames 9-10: regrowing the table re-seeds on kept-layer sync and recovers reuse next frame.
    renderer.set_spatial_nodes(&nodes);
    renderer.next_instances(9, None, &scene);
    renderer.prepare_ui(&device, &queue, &mut atlas, &scene, size);
    draw_submit(&mut renderer);
    renderer.next_instances(10, None, &scene);
    renderer.prepare_ui(&device, &queue, &mut atlas, &scene, size);
    assert_eq!(renderer.layers_fx().prepares, prepares1);
    assert_eq!(renderer.layer_stats().extra_passes, 0);

    // Opening `Kind::Layer` marker with `spatial_id != 0` tracks slot 1 and invalidates on shrink
    // even when slot 1 held `IDENTITY` bytes.
    renderer.set_spatial_nodes(&[SpatialNode::IDENTITY, SpatialNode::IDENTITY]);
    let tagged_marker = vec![
        Instance::begin_layer([40.0, 10.0, 40.0, 40.0], NO_CLIP, LayerSpec { opacity: 0.6, ..Default::default() })
            .with_spatial_id(1),
        rect_inst([44.0, 14.0, 20.0, 20.0], [0.5, 0.5, 0.9, 1.0]),
        Instance::end_layer(),
    ];
    renderer.prepare(&device, &queue, &mut atlas, &tagged_marker, size);
    draw_submit(&mut renderer);
    assert_eq!(renderer.layers_fx().targets[0].as_ref().unwrap().rendered_spatial_mask, [1 << 1, 0, 0, 0]);
    assert_eq!(crate::layers::rest::unconfirmed_extra_passes(&renderer), 0);
    renderer.set_spatial_nodes(&[]);
    assert_eq!(crate::layers::rest::unconfirmed_extra_passes(&renderer), 1);
    renderer.prepare(&device, &queue, &mut atlas, &tagged_marker, size);
    assert!(renderer.layers_fx().targets[0].as_ref().unwrap().rendered_sig.is_none());
}

/// Regression test for #13902: a flat glyph-bearing isolated layer (such as a Markdown table
/// body's corner cell with a fractional `clip_soft(0.0)` edge inside a `clip_rounded` body at
/// 1.8x scale) reused via `RELATIVE_BIT` after an integer-pixel translation skips `paint_layers`'s
/// projection write. A later `layers_kept` re-render triggered by an unrelated
/// `atlas_content_gen` bump must upload the new `rect` projection instead of re-rendering against
/// the old confirmed origin and baking a blank offscreen texture.
#[test]
fn translated_relative_glyph_layer_refreshes_projection_on_kept_atlas_bump() {
    crate::install_fx_bootstrap();
    crate::layers::register_layer_effects();
    let Some((device, queue)) = test_device_and_queue() else {
        return;
    };
    let size = (192u32, 192u32);
    let readback = device.adapter_info().backend != rune_gpu::Backend::Noop;
    let mut renderer = Renderer::new(&device, OFFSCREEN_FORMAT);
    renderer.set_host_hooks(Some(std::sync::Arc::new(LiveHostHooks)));
    let target = Offscreen::with_format(&device, size.0, size.1, OFFSCREEN_FORMAT);
    let mut atlas = rune_text::Atlas::new();

    // Fractional clip edge forces `Disposition::Render { cache: None }` (not an integer scissor),
    // while `fade[3] != 0` mirrors a rounded ancestor clip carried on the cell's glyphs.
    let corner_cell = |x: f32, y: f32, with_prefix: bool| {
        let mut out = Vec::new();
        if with_prefix {
            out.push(Instance::begin_layer(
                [120.0, 10.0, 60.0, 32.0],
                [120.0, 10.4, 180.0, 41.4],
                LayerSpec::default(),
            ));
            let mut pr = rect_inst([124.0, 14.0, 40.0, 20.0], [0.1, 0.7, 0.3, 1.0]);
            pr.params[3] = 1.0;
            out.push(pr);
            out.push(Instance::end_layer());
        }
        let body_clip = [x, y, x + 100.0, y + 80.0];
        let mut swatch = rect_inst([x + 6.0, y + 6.0, 48.0, 20.0], [0.9, 0.02, 0.05, 1.0]);
        swatch.params[3] = 1.0;
        swatch.clip = body_clip;
        let mut glyph = glyph_inst([x + 10.0, y + 8.0, 16.0, 16.0]);
        glyph.clip = body_clip;
        glyph.fade[3] = crate::pack_clip_radii(body_clip, [5.4; 4]);
        out.push(Instance::begin_layer(
            [x, y, 60.0, 32.0],
            [x, y + 0.4, x + 60.0, y + 31.4],
            LayerSpec::default(),
        ));
        out.push(swatch);
        out.push(glyph);
        out.push(Instance::end_layer());
        out
    };

    let draw_once = |r: &Renderer| {
        let mut enc = device.create_command_encoder(&Default::default());
        r.draw(&mut enc, &target.view, [0.0, 0.0, 0.0, 1.0]);
        if readback {
            target.copy(&mut enc);
        }
        let _ = r.submit(&queue, enc);
        if readback {
            Some(target.read(&device))
        } else {
            rune_gpu::health::poll(&device, rune_gpu::PollType::wait_indefinitely()).expect("poll");
            None
        }
    };
    let pixel_at = |px: &[u8], x: u32, y: u32| {
        let off = ((y * size.0 + x) * 4) as usize;
        [px[off], px[off + 1], px[off + 2], px[off + 3]]
    };

    // Frame 1: encode and confirm at y = 10.
    let s1 = corner_cell(10.0, 10.0, false);
    renderer.next_instances(1, None, &s1);
    renderer.prepare_ui(&device, &queue, &mut atlas, &s1, size);
    let r1 = renderer.layers_fx().planner.dispositions[0].rect();
    {
        let t = renderer.layers_fx().targets[0].as_ref().unwrap();
        let sig = t.rendered_sig.expect("flat glyph layer records render sig");
        assert!(sig.is_relative(), "integer-origin flat glyph layer must use RELATIVE_BIT");
        assert_ne!(sig.atlas_gen, 0, "glyph layer must track atlas_content_gen");
        assert_eq!(renderer.layers_fx().slabs.projection_value(t.slab_slot.index()), Some(r1));
    }
    if let Some(px1) = draw_once(&renderer) {
        let p = pixel_at(&px1, 40, 20);
        assert!(p[0] > 150 && p[1] < 100, "frame 1 swatch must render at y=10, got {p:?}");
    }

    // Frame 2: translate by an integer +80 px (disjoint from r1); target reuses via RELATIVE_BIT.
    let s2 = corner_cell(10.0, 90.0, false);
    renderer.next_instances(2, None, &s2);
    renderer.prepare_ui(&device, &queue, &mut atlas, &s2, size);
    let prepares2 = renderer.layers_fx().prepares;
    let r2 = renderer.layers_fx().planner.dispositions[0].rect();
    assert_ne!(r1, r2);
    assert!(
        renderer.layers_fx().targets[0].as_ref().unwrap().skip_render,
        "integer-translated glyph layer must reuse its offscreen target",
    );
    let px2 = draw_once(&renderer);
    if let Some(ref px) = px2 {
        let p = pixel_at(px, 40, 100);
        assert!(p[0] > 150 && p[1] < 100, "frame 2 swatch must composite at y=90, got {p:?}");
        assert_eq!(pixel_at(px, 40, 20), [0, 0, 0, 255], "old y=10 spot must be clear");
    }

    // Frame 3: identical scene (kept-layer fast path) after an unrelated glyph atlas bump.
    renderer.layers.bump_atlas_content_gen();
    renderer.next_instances(3, None, &s2);
    renderer.prepare_ui(&device, &queue, &mut atlas, &s2, size);
    assert_eq!(renderer.layers_fx().prepares, prepares2, "must take layers_kept fast path");
    {
        let fx = renderer.layers_fx();
        let t = fx.targets[0].as_ref().unwrap();
        assert!(!t.skip_render, "atlas bump must invalidate glyph layer");
        assert_eq!(
            fx.slabs.projection_value(t.slab_slot.index()),
            Some(r2),
            "sync_kept_layer_reuse must update projection from stale {r1:?} to {r2:?}",
        );
    }
    let px3 = draw_once(&renderer);
    if let (Some(p2), Some(p3)) = (&px2, &px3) {
        assert_eq!(p3, p2, "frame 3 kept-layer re-render must stay visible at y=90");
    }

    // Frame 4: stationary again; reuse recovers with the valid re-rendered target.
    renderer.next_instances(4, None, &s2);
    renderer.prepare_ui(&device, &queue, &mut atlas, &s2, size);
    assert_eq!(renderer.layers_fx().prepares, prepares2);
    assert!(renderer.layers_fx().targets[0].as_ref().unwrap().skip_render);
    if let (Some(p2), Some(p4)) = (&px2, &draw_once(&renderer)) {
        assert_eq!(p4, p2, "frame 4 reused target must match frame 2");
    }

    // Frame 5-6: also cover Pass 2 donor swap (prefix layer inserted while cell shifts to y=140)
    // followed by a kept-layer atlas bump.
    let s5 = corner_cell(10.0, 140.0, true);
    renderer.next_instances(5, None, &s5);
    renderer.prepare_ui(&device, &queue, &mut atlas, &s5, size);
    let prepares5 = renderer.layers_fx().prepares;
    let r5 = renderer.layers_fx().planner.dispositions[1].rect();
    assert!(renderer.layers_fx().targets[1].as_ref().unwrap().skip_render, "donor swap must reuse");
    let px5 = draw_once(&renderer);
    renderer.layers.bump_atlas_content_gen();
    renderer.next_instances(6, None, &s5);
    renderer.prepare_ui(&device, &queue, &mut atlas, &s5, size);
    assert_eq!(renderer.layers_fx().prepares, prepares5);
    {
        let fx = renderer.layers_fx();
        let t = fx.targets[1].as_ref().unwrap();
        assert!(!t.skip_render);
        assert_eq!(fx.slabs.projection_value(t.slab_slot.index()), Some(r5));
    }
    if let (Some(p5), Some(p6)) = (&px5, &draw_once(&renderer)) {
        assert_eq!(p6, p5, "frame 6 donor-swapped kept-layer re-render must stay visible at y=140");
    }
}
