use super::block_hash::{changes_layer_structure, index_in_scopes};
#[cfg(not(target_arch = "wasm32"))]
use super::occlude::Occlusion;
use super::occlude::preserves_occlusion;
use super::*;

fn rect(x: f32, y: f32, w: f32, h: f32, fill: [f32; 4]) -> Instance {
    Instance {
        rect: [x, y, w, h],
        fill,
        params: [0.0, KIND_RECT, 0.0, 1.0],
        clip: NO_CLIP,
        ..Zeroable::zeroed()
    }
}

fn glyph(x: f32, y: f32, w: f32, h: f32, fill: [f32; 4]) -> Instance {
    Instance {
        rect: [x, y, w, h],
        fill,
        params: [0.0, KIND_GLYPH, 0.0, 1.0],
        clip: NO_CLIP,
        ..Zeroable::zeroed()
    }
}

fn dashed(x: f32, y: f32, w: f32, h: f32, phase: f32) -> Instance {
    Instance {
        rect: [x, y, w, h],
        fill: [0.4, 0.7, 1.0, 1.0],
        params: [2.0, KIND_DASHED, 0.0, 1.0],
        uv: [6.0, 4.0, phase, 0.0],
        clip: NO_CLIP,
        ..Zeroable::zeroed()
    }
}

fn radial(x: f32, y: f32, w: f32, h: f32, angle: f32) -> Instance {
    Instance {
        rect: [x, y, w, h],
        fill: [0.2, 0.6, 1.0, 1.0],
        border: [0.8, 0.3, 1.0, 1.0],
        params: [0.0, KIND_RADIAL, 0.0, 1.0],
        uv: [w * 0.5, h * 0.5, -1.0, angle],
        clip: NO_CLIP,
        ..Zeroable::zeroed()
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn visible_ranges(occ: &Occlusion, span: std::ops::Range<u32>, cull_end: u32) -> Vec<std::ops::Range<u32>> {
    let mut out = Vec::new();
    occ.for_each_visible(span, cull_end, |r| out.push(r));
    out
}

#[cfg(not(target_arch = "wasm32"))]
fn assert_occlusion_parity(actual: &Occlusion, scene: &[Instance], label: &str) {
    let mut fresh = Occlusion::default();
    fresh.rebuild_with_fences(scene, &[]);
    assert_eq!(actual.culled_count(), fresh.culled_count(), "{label}: culled_count mismatch");
    for i in 0..scene.len() {
        assert_eq!(actual.occluded_by(i), fresh.occluded_by(i), "{label}: occluded_by({i}) mismatch");
    }
    let n = scene.len() as u32;
    assert_eq!(visible_ranges(actual, 0..n, n), visible_ranges(&fresh, 0..n, n), "{label}: visible_ranges mismatch");
}

#[test]
fn preserves_occlusion_for_color_and_phase_updates() {
    // Small blinking caret rect (`2 x 18`, area < MIN_OCCLUDER_AREA): alpha 0 -> 1 never occludes.
    let caret_off = rect(10.0, 10.0, 2.0, 18.0, [0.9, 0.9, 0.9, 0.0]);
    let caret_on = rect(10.0, 10.0, 2.0, 18.0, [0.9, 0.9, 0.9, 1.0]);
    assert!(preserves_occlusion(&caret_off, &caret_on));

    // Opaque modal rect changing only RGB fill and border colour stays the exact same occluder.
    let modal_a = Instance {
        border: [0.1, 0.1, 0.1, 1.0],
        params: [2.0, KIND_RECT, 0.0, 1.0],
        ..rect(0.0, 0.0, 300.0, 250.0, [0.2, 0.3, 0.4, 1.0])
    };
    let modal_b = Instance {
        border: [0.4, 0.5, 0.6, 1.0],
        fill: [0.3, 0.4, 0.5, 1.0],
        ..modal_a
    };
    assert!(preserves_occlusion(&modal_a, &modal_b));

    // Non-occluder glyph colour tint, dashed spinner phase, radial conic angle, and image opacity.
    assert!(preserves_occlusion(
        &glyph(20.0, 20.0, 12.0, 16.0, [1.0, 1.0, 1.0, 1.0]),
        &glyph(20.0, 20.0, 12.0, 16.0, [0.4, 0.8, 1.0, 0.6]),
    ));
    assert!(preserves_occlusion(
        &dashed(40.0, 40.0, 24.0, 24.0, 0.0),
        &dashed(40.0, 40.0, 24.0, 24.0, 5.5),
    ));
    assert!(preserves_occlusion(
        &radial(80.0, 40.0, 24.0, 24.0, 0.0),
        &radial(80.0, 40.0, 24.0, 24.0, 1.7),
    ));
    let img_a = Instance {
        rect: [120.0, 40.0, 32.0, 32.0],
        fill: [1.0, 1.0, 1.0, 1.0],
        params: [0.0, KIND_IMAGE, 0.0, 1.0],
        uv: [0.0, 0.0, 32.0, 32.0],
        clip: NO_CLIP,
        ..Zeroable::zeroed()
    };
    let img_b = Instance { fill: [1.0, 1.0, 1.0, 0.5], uv: [32.0, 0.0, 32.0, 32.0], ..img_a };
    assert!(preserves_occlusion(&img_a, &img_b));
}

#[test]
fn invalidates_occlusion_for_structural_and_geometry_changes() {
    let modal = rect(0.0, 0.0, 300.0, 250.0, [0.2, 0.3, 0.4, 1.0]);

    // Position, size, or clip change on any rect invalidates.
    assert!(!preserves_occlusion(&modal, &rect(4.0, 0.0, 300.0, 250.0, modal.fill)));
    assert!(!preserves_occlusion(&modal, &rect(0.0, 0.0, 290.0, 250.0, modal.fill)));
    assert!(!preserves_occlusion(&modal, &Instance { clip: [0.0, 0.0, 200.0, 200.0], ..modal }));

    // Alpha change on an opaque occluder, corner radius, border width, soft edge, fade, or NaN.
    assert!(!preserves_occlusion(&modal, &Instance { fill: [0.2, 0.3, 0.4, 0.5], ..modal }));
    assert!(!preserves_occlusion(&modal, &Instance { radii: [20.0; 4], ..modal }));
    assert!(!preserves_occlusion(&modal, &Instance { params: [8.0, KIND_RECT, 0.0, 1.0], ..modal }));
    assert!(!preserves_occlusion(&modal, &Instance { params: [0.0, KIND_RECT, 2.0, 1.0], ..modal }));
    assert!(!preserves_occlusion(&modal, &Instance { fade: [0, 0, 0, 1], ..modal }));
    assert!(!preserves_occlusion(&modal, &Instance { fill: [f32::NAN, 0.3, 0.4, 1.0], ..modal }));

    // Kind changes and barrier kinds (`Layer`, `LayerEnd`, `Effect`, `BackdropBlur`).
    assert!(!preserves_occlusion(&modal, &glyph(0.0, 0.0, 300.0, 250.0, modal.fill)));
    let layer = Instance::begin_layer([0.0, 0.0, 100.0, 100.0], NO_CLIP, LayerSpec::default());
    assert!(!preserves_occlusion(&layer, &layer));
    let end = Instance::end_layer();
    assert!(!preserves_occlusion(&end, &end));
    let blur = Instance {
        rect: [0.0, 0.0, 100.0, 100.0],
        params: [6.0, KIND_BACKDROP_BLUR, 0.0, 1.0],
        clip: NO_CLIP,
        ..Zeroable::zeroed()
    };
    assert!(!preserves_occlusion(&blur, &blur));
    let effect = Instance {
        rect: [0.0, 0.0, 100.0, 100.0],
        params: [0.0, KIND_EFFECT, 0.0, 1.0],
        clip: NO_CLIP,
        ..Zeroable::zeroed()
    };
    assert!(!preserves_occlusion(&effect, &effect));

    // Rotating a glyph or switching its LCD flag changes `candidate_bounds`.
    let g = glyph(20.0, 20.0, 12.0, 16.0, [1.0; 4]);
    assert!(!preserves_occlusion(&g, &Instance { params: [0.5, KIND_GLYPH, 0.0, 1.0], ..g }));
    assert!(!preserves_occlusion(&g, &Instance { params: [0.0, KIND_GLYPH, 0.0, -1.0], ..g }));
}

#[test]
fn index_in_scopes_matches_sorted_disjoint_ranges() {
    let scopes = [(10, 20), (50, 50), (80, 95)];
    assert!(!index_in_scopes(0, &[]));
    assert!(!index_in_scopes(9, &scopes));
    assert!(index_in_scopes(10, &scopes));
    assert!(index_in_scopes(15, &scopes));
    assert!(index_in_scopes(20, &scopes));
    assert!(!index_in_scopes(21, &scopes));
    assert!(!index_in_scopes(49, &scopes));
    assert!(index_in_scopes(50, &scopes));
    assert!(!index_in_scopes(51, &scopes));
    assert!(index_in_scopes(80, &scopes));
    assert!(index_in_scopes(95, &scopes));
    assert!(!index_in_scopes(96, &scopes));
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn skip_occlusion_rebuild_on_color_and_phase_updates_matches_full_rebuild() {
    let Some(gpu) = Gpu::test_headless_or_noop() else { return };
    let (device, queue) = (&gpu.device, &gpu.queue);
    let mut renderer = Renderer::new(device, OFFSCREEN_FORMAT);
    let mut text = crate::text::TextSystem::new(&[], ("Inter", "Inter"));
    let viewport = (400, 300);

    let mut scene = vec![
        rect(40.0, 40.0, 50.0, 50.0, [0.9, 0.2, 0.2, 1.0]),   // 0: occluded by modal
        glyph(60.0, 60.0, 16.0, 16.0, [1.0, 1.0, 1.0, 1.0]),  // 1: occluded by modal
        rect(10.0, 10.0, 240.0, 200.0, [0.2, 0.3, 0.5, 1.0]), // 2: opaque modal occluder
        rect(280.0, 20.0, 2.0, 18.0, [0.9, 0.9, 0.9, 0.0]),   // 3: blinking caret
        dashed(300.0, 20.0, 24.0, 24.0, 0.0),                 // 4: dashed spinner
        radial(340.0, 20.0, 24.0, 24.0, 0.0),                 // 5: conic spinner
        glyph(300.0, 60.0, 16.0, 16.0, [0.8, 0.8, 0.8, 1.0]), // 6: hover-tinted glyph
    ];

    renderer.next_instances(1, None, &scene);
    renderer.prepare_ui(device, queue, &mut text.atlas, &scene, viewport);
    assert_eq!(renderer.uploads.occlusion.culled_count(), 2);
    let rebuilds_1 = renderer.uploads.occlusion.rebuilds;

    // Color/phase-only update via `diff_with_shadow` skips `Occlusion::rebuild`.
    scene[2].fill = [0.25, 0.35, 0.55, 1.0];
    scene[3].fill[3] = 1.0;
    scene[4].uv[2] = 4.0;
    scene[5].uv[3] = 1.2;
    scene[6].fill = [0.3, 0.7, 1.0, 1.0];
    renderer.next_instances(2, None, &scene);
    renderer.prepare_ui(device, queue, &mut text.atlas, &scene, viewport);
    assert_eq!(renderer.uploads.occlusion.rebuilds, rebuilds_1, "color/phase edits must skip Occlusion::rebuild");
    assert_occlusion_parity(&renderer.uploads.occlusion, &scene, "diff_with_shadow color/phase");

    // Loop-only `write_patched_slots` on caret alpha also skips `Occlusion::rebuild`.
    scene[3].fill[3] = 0.0;
    renderer.next_instances(2, Some(vec![3]), &scene);
    renderer.prepare_ui(device, queue, &mut text.atlas, &scene, viewport);
    assert_eq!(renderer.uploads.occlusion.rebuilds, rebuilds_1, "patched caret blink must skip Occlusion::rebuild");
    assert_occlusion_parity(&renderer.uploads.occlusion, &scene, "write_patched_slots caret blink");

    // Geometry move on modal triggers rebuild and uncovers background rects.
    scene[2].rect[0] = 200.0;
    renderer.next_instances(3, None, &scene);
    renderer.prepare_ui(device, queue, &mut text.atlas, &scene, viewport);
    assert_eq!(renderer.uploads.occlusion.rebuilds, rebuilds_1 + 1);
    assert_occlusion_parity(&renderer.uploads.occlusion, &scene, "modal moved");

    // Move back, then drop modal alpha -> rebuilds and uncovers.
    scene[2].rect[0] = 10.0;
    renderer.next_instances(4, None, &scene);
    renderer.prepare_ui(device, queue, &mut text.atlas, &scene, viewport);
    assert_eq!(renderer.uploads.occlusion.culled_count(), 2);
    let rebuilds_before_alpha = renderer.uploads.occlusion.rebuilds;

    scene[2].fill[3] = 0.5;
    renderer.next_instances(5, None, &scene);
    renderer.prepare_ui(device, queue, &mut text.atlas, &scene, viewport);
    assert_eq!(renderer.uploads.occlusion.rebuilds, rebuilds_before_alpha + 1);
    assert_occlusion_parity(&renderer.uploads.occlusion, &scene, "modal translucent");

    // Restore opaque modal, then append an instance (length change) -> rebuilds.
    scene[2].fill[3] = 1.0;
    renderer.next_instances(6, None, &scene);
    renderer.prepare_ui(device, queue, &mut text.atlas, &scene, viewport);
    let rebuilds_before_len = renderer.uploads.occlusion.rebuilds;
    scene.push(rect(360.0, 200.0, 10.0, 10.0, [0.5; 4]));
    renderer.next_instances(7, None, &scene);
    renderer.prepare_ui(device, queue, &mut text.atlas, &scene, viewport);
    assert_eq!(renderer.uploads.occlusion.rebuilds, rebuilds_before_len + 1);
    assert_occlusion_parity(&renderer.uploads.occlusion, &scene, "length changed");
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn skip_prepare_layers_when_changes_are_outside_layer_scopes() {
    let Some(gpu) = Gpu::test_headless_or_noop() else { return };
    rune_render::layers::register_layer_effects();
    let (device, queue) = (&gpu.device, &gpu.queue);
    let mut renderer = Renderer::new(device, OFFSCREEN_FORMAT);
    let mut text = crate::text::TextSystem::new(&[], ("Inter", "Inter"));
    let viewport = (400, 300);

    let mut cached_open = Instance::begin_layer([20.0, 140.0, 80.0, 60.0], NO_CLIP, LayerSpec::default());
    cached_open.params[3] = 1.0;
    cached_open.radii = pack_u64_f32(42);
    cached_open.uv = pack_u64_f32(99);

    let mut scene = vec![
        rect(4.0, 4.0, 2.0, 18.0, [1.0, 1.0, 1.0, 0.0]), // 0: blinking caret before layers
        Instance::begin_layer([20.0, 20.0, 80.0, 60.0], NO_CLIP, LayerSpec { opacity: 0.5, ..Default::default() }), // 1
        rect(24.0, 24.0, 40.0, 30.0, [0.3, 0.6, 0.9, 1.0]), // 2: child inside opacity layer
        Instance::end_layer(),                               // 3
        cached_open,                                         // 4: El::cache layer
        rect(24.0, 144.0, 40.0, 30.0, [0.9, 0.4, 0.2, 1.0]), // 5: child inside cached layer
        Instance::end_layer(),                               // 6
        dashed(200.0, 20.0, 24.0, 24.0, 0.0),                // 7: spinner after layers
    ];

    // Frame 1: initial prepare (cache misses -> Disposition::Render { cache: Some(_) }).
    renderer.next_instances(1, None, &scene);
    renderer.prepare_ui(device, queue, &mut text.atlas, &scene, viewport);
    let prepares_1 = renderer.layers_fx().prepares;
    let scoped_1 = renderer.layers_fx().scoped_scans;

    // Frame 2: identical scene must still re-plan once so the cached layer transitions Render -> Cached,
    // using the scoped layer scan instead of scanning the entire instance stream.
    let mut enc = device.create_command_encoder(&Default::default());
    renderer.encode_layers(&mut enc);
    renderer.submit(queue, enc);
    renderer.next_instances(2, None, &scene);
    renderer.prepare_ui(device, queue, &mut text.atlas, &scene, viewport);
    assert_eq!(renderer.layers_fx().prepares, prepares_1 + 1, "Render->Cached transition must re-plan");
    assert_eq!(renderer.layers_fx().scoped_scans, scoped_1 + 1, "same-structure re-plan must use scoped scan");

    // Frame 3: caret blink and spinner phase outside all layer scopes skip BOTH prepare_layers and Occlusion::rebuild.
    let prepares_steady = renderer.layers_fx().prepares;
    let rebuilds_steady = renderer.uploads.occlusion.rebuilds;
    scene[0].fill[3] = 1.0;
    scene[7].uv[2] = 3.5;
    renderer.next_instances(3, None, &scene);
    renderer.prepare_ui(device, queue, &mut text.atlas, &scene, viewport);
    assert_eq!(renderer.layers_fx().prepares, prepares_steady, "edits outside layer scopes must skip prepare_layers");
    assert_eq!(renderer.uploads.occlusion.rebuilds, rebuilds_steady, "non-structural edits must skip Occlusion::rebuild");

    // Frame 4: moving a child inside the opacity layer triggers prepare_layers via scoped scan and updates plan edges.
    let edges_before = renderer.layers_fx().plan_edges(0);
    let scoped_before = renderer.layers_fx().scoped_scans;
    scene[2].rect = [24.0, 24.0, 110.0, 50.0];
    renderer.next_instances(4, None, &scene);
    renderer.prepare_ui(device, queue, &mut text.atlas, &scene, viewport);
    assert_eq!(renderer.layers_fx().prepares, prepares_steady + 1, "edit inside layer scope must re-plan");
    assert_eq!(renderer.layers_fx().scoped_scans, scoped_before + 1, "same-structure in-layer edit must use scoped scan");
    assert!(renderer.layers_fx().plan_edges(0)[2] > edges_before[2], "layer bounds must reflect moved child");

    // Frame 5: viewport resize must re-plan even with unchanged instances.
    let prepares_before_resize = renderer.layers_fx().prepares;
    renderer.next_instances(5, None, &scene);
    renderer.prepare_ui(device, queue, &mut text.atlas, &scene, (500, 350));
    assert_eq!(renderer.layers_fx().prepares, prepares_before_resize + 1, "viewport resize must re-plan layers");
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn rebind_all_and_clear_layer_cache_tags_invalidate_kept_layer_plan() {
    let Some(gpu) = Gpu::test_headless_or_noop() else { return };
    rune_render::layers::register_layer_effects();
    let (device, queue) = (&gpu.device, &gpu.queue);
    let mut renderer = Renderer::new(device, OFFSCREEN_FORMAT);
    let mut text = crate::text::TextSystem::new(&[], ("Inter", "Inter"));
    let viewport = (400, 300);

    let mut cached_open = Instance::begin_layer([20.0, 140.0, 80.0, 60.0], NO_CLIP, LayerSpec::default());
    cached_open.params[3] = 1.0;
    cached_open.radii = pack_u64_f32(77);
    cached_open.uv = pack_u64_f32(88);

    let mut scene = vec![
        rect(4.0, 4.0, 2.0, 18.0, [1.0, 1.0, 1.0, 0.0]),
        cached_open,
        rect(24.0, 144.0, 40.0, 30.0, [0.9, 0.4, 0.2, 1.0]),
        Instance::end_layer(),
    ];

    // Frame 1 -> encode -> Frame 2 settles the cached layer into `Disposition::Cached`.
    renderer.next_instances(1, None, &scene);
    renderer.prepare_ui(device, queue, &mut text.atlas, &scene, viewport);
    let mut enc = device.create_command_encoder(&Default::default());
    renderer.encode_layers(&mut enc);
    renderer.submit(queue, enc);
    renderer.next_instances(2, None, &scene);
    renderer.prepare_ui(device, queue, &mut text.atlas, &scene, viewport);

    // Steady out-of-scope edit skips `prepare_layers`.
    let prepares_steady = renderer.layers_fx().prepares;
    scene[0].fill[3] = 1.0;
    renderer.next_instances(3, None, &scene);
    renderer.prepare_ui(device, queue, &mut text.atlas, &scene, viewport);
    assert_eq!(renderer.layers_fx().prepares, prepares_steady, "steady edit must skip prepare_layers");

    // `rebind_all` bumps `Layers::bindings` and invalidates `Target::composite`; next prepare must re-plan.
    renderer.rebind_all(device);
    scene[0].fill[3] = 0.5;
    renderer.next_instances(4, None, &scene);
    renderer.prepare_ui(device, queue, &mut text.atlas, &scene, viewport);
    assert_eq!(renderer.layers_fx().prepares, prepares_steady + 1, "rebind_all must invalidate kept layer plan");

    // `clear_layer_cache_tags` drops `t.cache`; next prepare must re-plan to re-render the cache.
    let prepares_before_clear = renderer.layers_fx().prepares;
    renderer.clear_layer_cache_tags();
    scene[0].fill[3] = 0.0;
    renderer.next_instances(5, None, &scene);
    renderer.prepare_ui(device, queue, &mut text.atlas, &scene, viewport);
    assert_eq!(
        renderer.layers_fx().prepares,
        prepares_before_clear + 1,
        "clear_layer_cache_tags must invalidate kept layer plan",
    );
}

#[test]
fn changes_layer_structure_ignores_same_kind_run_reclassification() {
    let small_rect = rect(0.0, 0.0, 40.0, 30.0, [0.3, 0.6, 0.9, 1.0]);
    let large_rect = rect(0.0, 0.0, 110.0, 50.0, [0.3, 0.6, 0.9, 1.0]);
    assert_eq!(RunKind::of(&small_rect), RunKind::RectOpaqueFlat);
    assert_eq!(RunKind::of(&large_rect), RunKind::RectOpaqueFlatLarge);
    assert!(!changes_layer_structure(&small_rect, &large_rect));

    let img_small = Instance {
        rect: [0.0, 0.0, 32.0, 32.0],
        fill: [1.0; 4],
        params: [0.0, KIND_IMAGE, 0.0, 0.0],
        uv: [0.0, 0.0, 32.0, 32.0],
        clip: NO_CLIP,
        ..Zeroable::zeroed()
    };
    let img_large_general = Instance {
        rect: [0.0, 0.0, 100.0, 100.0],
        params: [1.0, KIND_IMAGE, 0.0, 0.0],
        fade: [0, 0, 0, 1],
        ..img_small
    };
    assert_eq!(RunKind::of(&img_small), RunKind::Image);
    assert_eq!(RunKind::of(&img_large_general), RunKind::ImageLarge);
    assert!(!changes_layer_structure(&img_small, &img_large_general));

    let glyph_atlas = glyph(0.0, 0.0, 12.0, 16.0, [1.0; 4]);
    let glyph_lcd = Instance { radii: [1.0, 0.0, 0.0, 0.0], params: [0.0, KIND_GLYPH, 1.0, 1.0], ..glyph_atlas };
    let glyph_outline = Instance { radii: [0.0, 0.0, 0.0, 1.0], ..glyph_atlas };
    assert_eq!(RunKind::of(&glyph_atlas), RunKind::AtlasGlyph);
    assert_eq!(RunKind::of(&glyph_lcd), RunKind::LcdGlyph);
    assert_eq!(RunKind::of(&glyph_outline), RunKind::OutlineGlyph);
    assert!(!changes_layer_structure(&glyph_atlas, &glyph_lcd));
    assert!(!changes_layer_structure(&glyph_atlas, &glyph_outline));

    let layer_a = Instance::begin_layer([0.0, 0.0, 80.0, 60.0], NO_CLIP, LayerSpec { opacity: 0.5, ..Default::default() });
    let layer_b = Instance::begin_layer([10.0, 10.0, 90.0, 70.0], NO_CLIP, LayerSpec { opacity: 0.8, ..Default::default() });
    let end = Instance::end_layer();
    let blur = Instance { rect: [0.0, 0.0, 80.0, 60.0], params: [6.0, KIND_BACKDROP_BLUR, 0.0, 1.0], clip: NO_CLIP, ..Zeroable::zeroed() };
    let effect = Instance { rect: [0.0, 0.0, 80.0, 60.0], params: [0.0, KIND_EFFECT, 0.0, 1.0], clip: NO_CLIP, ..Zeroable::zeroed() };
    assert!(!changes_layer_structure(&layer_a, &layer_b));
    assert!(changes_layer_structure(&small_rect, &layer_a));
    assert!(changes_layer_structure(&layer_a, &small_rect));
    assert!(changes_layer_structure(&small_rect, &end));
    assert!(changes_layer_structure(&small_rect, &blur));
    assert!(changes_layer_structure(&small_rect, &effect));
    assert!(changes_layer_structure(&blur, &effect));
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn rect_large_rebatch_preserves_scoped_layer_scan_while_structural_change_invalidates() {
    let Some(gpu) = Gpu::test_headless_or_noop() else { return };
    rune_render::layers::register_layer_effects();
    let (device, queue) = (&gpu.device, &gpu.queue);
    let mut renderer = Renderer::new(device, OFFSCREEN_FORMAT);
    let mut text = crate::text::TextSystem::new(&[], ("Inter", "Inter"));
    let viewport = (400, 300);

    let mut scene = vec![
        rect(4.0, 4.0, 40.0, 30.0, [0.9, 0.9, 0.9, 1.0]), // 0: small rect outside layers (1200 px^2)
        Instance::begin_layer([20.0, 20.0, 80.0, 60.0], NO_CLIP, LayerSpec { opacity: 0.5, ..Default::default() }), // 1
        rect(24.0, 24.0, 40.0, 30.0, [0.3, 0.6, 0.9, 1.0]), // 2: small rect inside layer (1200 px^2)
        Instance::end_layer(),                               // 3
        rect(160.0, 20.0, 20.0, 20.0, [0.5, 0.5, 0.5, 1.0]), // 4: outside layers
        rect(190.0, 20.0, 20.0, 20.0, [0.6, 0.6, 0.6, 1.0]), // 5: outside layers
        rect(220.0, 20.0, 20.0, 20.0, [0.7, 0.7, 0.7, 1.0]), // 6: outside layers
    ];

    // Frame 1: initial prepare establishes scopes [(1, 3)] and small RunKind::Rect classification.
    renderer.next_instances(1, None, &scene);
    renderer.prepare_ui(device, queue, &mut text.atlas, &scene, viewport);
    assert_eq!(renderer.kinds[0], RunKind::RectOpaqueFlat);
    assert_eq!(renderer.kinds[2], RunKind::RectOpaqueFlat);
    assert_eq!(renderer.layers_fx().top_scopes_for(scene.len()), Some(&[(1, 3)][..]));

    // Frame 2 (shadow diff): crossing LARGE_IMAGE_MIN_AREA (4096 px^2) inside a layer MUST
    // rebatch draw spans to RunKind::RectLarge while keeping the scoped layer scan.
    let runs_1 = renderer.uploads.batch_runs;
    let prepares_1 = renderer.layers_fx().prepares;
    let scoped_1 = renderer.layers_fx().scoped_scans;
    let edges_1 = renderer.layers_fx().plan_edges(0);
    scene[2].rect = [24.0, 24.0, 110.0, 50.0]; // 5500 px^2 >= 4096
    renderer.next_instances(2, None, &scene);
    renderer.prepare_ui(device, queue, &mut text.atlas, &scene, viewport);
    assert_eq!(renderer.uploads.batch_runs, runs_1 + 1, "crossing 4096 px^2 must trigger draw rebatch");
    assert_eq!(renderer.kinds[2], RunKind::RectOpaqueFlatLarge);
    assert_eq!(renderer.layers_fx().prepares, prepares_1 + 1, "in-layer resize must re-plan layers");
    assert_eq!(renderer.layers_fx().scoped_scans, scoped_1 + 1, "RectLarge rebatch must preserve scoped layer scan");
    assert!(renderer.layers_fx().plan_edges(0)[2] > edges_1[2], "layer bounds must expand with resized child");

    // Frame 3 (shadow diff): crossing 4096 px^2 outside all layer scopes MUST rebatch draw spans
    // while still skipping prepare_layers altogether.
    let runs_2 = renderer.uploads.batch_runs;
    let prepares_2 = renderer.layers_fx().prepares;
    scene[0].rect = [4.0, 4.0, 100.0, 60.0]; // 6000 px^2 >= 4096
    renderer.next_instances(3, None, &scene);
    renderer.prepare_ui(device, queue, &mut text.atlas, &scene, viewport);
    assert_eq!(renderer.uploads.batch_runs, runs_2 + 1, "out-of-layer RectLarge transition must rebatch");
    assert_eq!(renderer.kinds[0], RunKind::RectOpaqueFlatLarge);
    assert_eq!(renderer.layers_fx().prepares, prepares_2, "out-of-layer RectLarge transition must skip prepare_layers");

    // Frame 4 (patched loop path): shrinking the in-layer rect back below 4096 px^2 MUST rebatch
    // to RunKind::Rect while still using the scoped layer scan.
    let runs_3 = renderer.uploads.batch_runs;
    let prepares_3 = renderer.layers_fx().prepares;
    let scoped_3 = renderer.layers_fx().scoped_scans;
    scene[2].rect = [24.0, 24.0, 40.0, 30.0]; // 1200 px^2 < 4096
    renderer.next_instances(3, Some(vec![2]), &scene);
    renderer.prepare_ui(device, queue, &mut text.atlas, &scene, viewport);
    assert_eq!(renderer.uploads.batch_runs, runs_3 + 1, "patched RectLarge->Rect must rebatch");
    assert_eq!(renderer.kinds[2], RunKind::RectOpaqueFlat);
    assert_eq!(renderer.layers_fx().prepares, prepares_3 + 1, "patched in-layer edit must re-plan layers");
    assert_eq!(renderer.layers_fx().scoped_scans, scoped_3 + 1, "patched RunKind change must preserve scoped scan");

    // Frame 5 (same-length structural change alongside an in-layer RectLarge transition in the
    // same diff span): adding a new Layer/LayerEnd pair MUST force a full layer scan even though
    // slot 2 already set rebatch, invalidate_occlusion, and layers_touched.
    let runs_4 = renderer.uploads.batch_runs;
    let prepares_4 = renderer.layers_fx().prepares;
    let scoped_4 = renderer.layers_fx().scoped_scans;
    scene[2].rect = [24.0, 24.0, 110.0, 50.0];
    scene[4] = Instance::begin_layer([180.0, 16.0, 40.0, 30.0], NO_CLIP, LayerSpec { opacity: 0.6, ..Default::default() });
    scene[6] = Instance::end_layer();
    renderer.next_instances(4, None, &scene);
    renderer.prepare_ui(device, queue, &mut text.atlas, &scene, viewport);
    assert_eq!(renderer.uploads.batch_runs, runs_4 + 1, "structural layer change must rebatch");
    assert_eq!(renderer.kinds[2], RunKind::RectOpaqueFlatLarge);
    assert_eq!(renderer.layers_fx().prepares, prepares_4 + 1, "structural layer change must re-plan layers");
    assert_eq!(renderer.layers_fx().scoped_scans, scoped_4, "structural layer change must force full scan");
    assert_eq!(renderer.layers_fx().top_scopes_for(scene.len()), Some(&[(1, 3), (4, 6)][..]));
}
