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
fn spatial_id_layer_fails_closed_when_spatial_nodes_update() {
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
        Instance::begin_layer(
            [40.0, 10.0, 40.0, 40.0],
            [40.0, 10.0, 80.0, 50.0],
            LayerSpec { opacity: 0.6, ..Default::default() },
        ),
        rect_inst([44.0, 14.0, 20.0, 20.0], [0.9, 0.3, 0.2, 1.0]).with_spatial_id(1),
        Instance::end_layer(),
        Instance::end_layer(),
    ];
    let node = |dx: f32| [
        crate::SpatialNode::IDENTITY,
        crate::SpatialNode { offset: [dx, 0.0], ..crate::SpatialNode::IDENTITY },
    ];

    // Frame 1: seed with `spatial_id == 1` descendant; `rendered_sig` stays `None`.
    renderer.set_spatial_nodes(&node(0.0));
    renderer.next_instances(1, None, &scene);
    renderer.prepare_ui(&device, &queue, &mut atlas, &scene, size);
    let mut enc1 = device.create_command_encoder(&Default::default());
    renderer.draw(&mut enc1, &target.view, [0.0; 4]);
    renderer.submit(&queue, enc1);
    assert!(renderer.layers_fx().targets[1].as_ref().unwrap().rendered_sig.is_none());
    assert_eq!(crate::layers::rest::unconfirmed_extra_passes(&renderer), 1);
    let prepares1 = renderer.layers_fx().prepares;

    // Frame 2: update spatial table and touch sibling; `try_keep_touched_layers` fails closed.
    renderer.set_spatial_nodes(&node(12.0));
    scene[1].fill = [0.2, 0.8, 0.2, 1.0];
    renderer.next_instances(2, None, &scene);
    renderer.prepare_ui(&device, &queue, &mut atlas, &scene, size);
    assert_eq!(renderer.layers_fx().prepares, prepares1 + 1);
    assert!(!renderer.layers_fx().targets[1].as_ref().unwrap().skip_render);
    assert!(renderer.layers_fx().targets[1].as_ref().unwrap().rendered_sig.is_none());
    assert_eq!(renderer.layer_stats().extra_passes, 1);
    let mut enc2 = device.create_command_encoder(&Default::default());
    renderer.draw(&mut enc2, &target.view, [0.0; 4]);
    renderer.submit(&queue, enc2);

    // Frame 3: update spatial table with identical instance bytes; kept-layer sync still re-renders.
    renderer.set_spatial_nodes(&node(24.0));
    renderer.next_instances(3, None, &scene);
    renderer.prepare_ui(&device, &queue, &mut atlas, &scene, size);
    assert!(!renderer.layers_fx().targets[1].as_ref().unwrap().skip_render);
    assert_eq!(renderer.layer_stats().extra_passes, 1);

    // Opening `Kind::Layer` marker with `spatial_id != 0` also leaves `rendered_sig == None`.
    let tagged_marker = vec![
        Instance::begin_layer([40.0, 10.0, 40.0, 40.0], NO_CLIP, LayerSpec { opacity: 0.6, ..Default::default() })
            .with_spatial_id(1),
        rect_inst([44.0, 14.0, 20.0, 20.0], [0.5, 0.5, 0.9, 1.0]),
        Instance::end_layer(),
    ];
    renderer.prepare(&device, &queue, &mut atlas, &tagged_marker, size);
    assert!(renderer.layers_fx().targets[0].as_ref().unwrap().rendered_sig.is_none());
}
