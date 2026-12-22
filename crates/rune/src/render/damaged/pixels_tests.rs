use bytemuck::Zeroable;

use crate::pixels::{ImageAtlas, Pixels};
use crate::render::{
    Gpu, Instance, KIND_BACKDROP_BLUR, KIND_IMAGE, KIND_RECT, KeptDraw, LayerSpec, NO_CLIP,
    OFFSCREEN_FORMAT, Renderer, pack_u64_f32,
};
use crate::window::damage::{Damage, GlyphAtlas, Plan};

fn solid_rgba(w: u32, h: u32, c: [u8; 4]) -> Vec<u8> {
    c.repeat((w * h) as usize)
}

fn render_target(gpu: &Gpu, size: (u32, u32)) -> (rune_gpu::Texture, rune_gpu::TextureView) {
    let tex = gpu.device.create_texture(&rune_gpu::TextureDescriptor {
        label: Some("pixels-damage-test-target"),
        size: rune_gpu::Extent3d { width: size.0, height: size.1, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: rune_gpu::TextureDimension::D2,
        format: OFFSCREEN_FORMAT,
        usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT
            | rune_gpu::TextureUsages::COPY_DST
            | rune_gpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let view = tex.create_view(&Default::default());
    (tex, view)
}

fn pixel_at(buf: &[u8], w: u32, x: u32, y: u32) -> [u8; 4] {
    let off = ((y * w + x) * 4) as usize;
    [buf[off], buf[off + 1], buf[off + 2], buf[off + 3]]
}

#[test]
fn upload_images_invalidates_cached_layer_sampling_updated_pixels_page() {
    let Some(gpu) = Gpu::test_headless() else { return };
    rune_render_fx::layers::register_layer_effects();
    let size = (96u32, 64u32);
    let clear = [0.0, 0.0, 0.0, 1.0];
    let px = Pixels::from_rgba(16, 16, solid_rgba(16, 16, [255, 0, 0, 255]));
    let mut images = ImageAtlas::default();
    let placed = images.place(&px, [32.0, 32.0]).expect("place pixels");
    images.end_frame();

    let mut open = Instance::begin_layer([16.0, 16.0, 32.0, 32.0], NO_CLIP, LayerSpec::default());
    open.params[3] = 1.0;
    open.radii = pack_u64_f32(7);
    open.uv = pack_u64_f32(99);
    let img = Instance {
        rect: [16.0, 16.0, 32.0, 32.0],
        fill: [0.0, 0.0, 0.0, 1.0],
        params: [placed.page as f32, KIND_IMAGE, 0.0, 1.0],
        uv: placed.rect.map(|v| v as f32),
        clip: NO_CLIP,
        ..Instance::zeroed()
    };
    let instances = vec![open, img, Instance::end_layer()];

    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let mut atlas = crate::text::Atlas::new();
    let (tex, view) = render_target(&gpu, size);
    let readback = rune_staging::Readback::new(&gpu.device, "cache-px-rb", size.0, size.1, 4);

    // Frame 1: upload red image and populate cached layer.
    renderer.upload_images(&gpu.device, &gpu.queue, &mut images);
    renderer.prepare_ui(&gpu.device, &gpu.queue, &mut atlas, &instances, size);
    assert!(renderer.layers_fx().has_pending_cache_renders(), "frame 1 populates El::cache");
    let mut enc = gpu.device.create_command_encoder(&Default::default());
    renderer.draw(&mut enc, &view, clear);
    readback.copy_from(&mut enc, &tex);
    renderer.submit(&gpu.queue, enc);
    let frame1 = readback.read(&gpu.device);
    let c1 = pixel_at(&frame1, size.0, 32, 32);
    assert!(c1[0] > 200 && c1[1] < 20 && c1[2] < 20, "frame 1 Rgba8 pixel must be red, got {c1:?}");

    // Frame 2: unchanged image -> cached layer is a hit (no re-render).
    renderer.upload_images(&gpu.device, &gpu.queue, &mut images);
    renderer.prepare_ui(&gpu.device, &gpu.queue, &mut atlas, &instances, size);
    assert!(!renderer.layers_fx().has_pending_cache_renders(), "unchanged frame must hit El::cache");

    // Frame 3: in-place same-size update red -> green -> upload_images MUST invalidate the cached layer!
    px.set(16, 16, solid_rgba(16, 16, [0, 255, 0, 255]));
    assert!(images.try_refresh_shown_in_place().is_some());
    renderer.upload_images(&gpu.device, &gpu.queue, &mut images);
    renderer.prepare_ui(&gpu.device, &gpu.queue, &mut atlas, &instances, size);
    assert!(
        renderer.layers_fx().has_pending_cache_renders(),
        "in-place image upload must invalidate enclosing El::cache so stale pixels are never shown"
    );
    let mut enc = gpu.device.create_command_encoder(&Default::default());
    renderer.draw(&mut enc, &view, clear);
    readback.copy_from(&mut enc, &tex);
    renderer.submit(&gpu.queue, enc);
    let frame3 = readback.read(&gpu.device);
    let c3 = pixel_at(&frame3, size.0, 32, 32);
    assert!(c3[1] > 200 && c3[0] < 20 && c3[2] < 20, "frame 3 Rgba8 pixel must be green (not stale red), got {c3:?}");
}

#[test]
fn in_place_pixels_update_respects_backdrop_blur_halo_and_takes_partial_when_disjoint() {
    let Some(gpu) = Gpu::test_headless() else { return };
    rune_render_fx::backdrop_blur::register_backdrop_blur();
    let size = (240u32, 120u32);
    let clear = [0.05, 0.05, 0.05, 1.0];
    let near_px = Pixels::from_rgba(16, 16, solid_rgba(16, 16, [255, 0, 0, 255]));
    let far_px = Pixels::from_rgba(16, 16, solid_rgba(16, 16, [0, 0, 255, 255]));
    let mut images = ImageAtlas::default();
    let p_near = images.place(&near_px, [24.0, 24.0]).expect("near slot");
    let p_far = images.place(&far_px, [24.0, 24.0]).expect("far slot");
    images.end_frame();

    let bg = Instance {
        rect: [0.0, 0.0, size.0 as f32, size.1 as f32],
        fill: clear,
        clip: NO_CLIP,
        params: [0.0, KIND_RECT, 0.0, 1.0],
        ..Instance::zeroed()
    };
    // Painted BEFORE blur, outside blur's quad `[48..88, 20..60]` but INSIDE its `+3σ` halo (`σ=8` -> +24 px).
    let near_img = Instance {
        rect: [28.0, 28.0, 16.0, 16.0],
        fill: [0.0, 0.0, 0.0, 1.0],
        params: [p_near.page as f32, KIND_IMAGE, 0.0, 1.0],
        uv: p_near.rect.map(|v| v as f32),
        clip: NO_CLIP,
        ..Instance::zeroed()
    };
    let blur = Instance {
        rect: [48.0, 20.0, 40.0, 40.0],
        fill: [0.0, 0.0, 0.0, 1.0],
        clip: NO_CLIP,
        params: [8.0, KIND_BACKDROP_BLUR, 0.0, 1.0],
        ..Instance::zeroed()
    };
    // Strictly disjoint from blur's quad and `+3σ` halo (`x = 180 >> 88 + 24`).
    let far_img = Instance {
        rect: [180.0, 40.0, 24.0, 24.0],
        fill: [0.0, 0.0, 0.0, 1.0],
        params: [p_far.page as f32, KIND_IMAGE, 0.0, 1.0],
        uv: p_far.rect.map(|v| v as f32),
        clip: NO_CLIP,
        ..Instance::zeroed()
    };
    let instances = vec![bg, near_img, blur, far_img];

    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let mut atlas = crate::text::Atlas::new();
    let mut damage = Damage::default();
    let (tex, view) = render_target(&gpu, size);
    let readback = rune_staging::Readback::new(&gpu.device, "blur-px-rb", size.0, size.1, 4);

    // Seed retained frame whole across the 2-frame Retained priming sequence
    // (frame 1: Cold -> Primed via PrimeDirect; frame 2: Allocate -> Current).
    for seed in 0..2u32 {
        renderer.upload_images(&gpu.device, &gpu.queue, &mut images);
        renderer.next_instances(1, None, &instances);
        renderer.prepare_ui(&gpu.device, &gpu.queue, &mut atlas, &instances, size);
        if seed == 0 {
            assert!(matches!(damage.plan_with_images_and_whole(None, &instances, size, clear, 1, GlyphAtlas::of(&atlas), [0.0; 2], true, false, &[]).plan, Plan::All(_)));
        }
        renderer.arm_damage_culled(&gpu.device, &gpu.queue, &instances, &[[0, 0, size.0, size.1]], clear, size, OFFSCREEN_FORMAT, true);
        let mut enc = gpu.device.create_command_encoder(&Default::default());
        assert!(renderer.draw_armed(&mut enc, &view));
        assert_eq!(renderer.damage_drawn(), Ok(KeptDraw::Whole));
        renderer.submit(&gpu.queue, enc);
    }

    // Frame 2: update ONLY `far_px` (disjoint from blur) -> MUST take `KeptDraw::Partial`!
    far_px.set(16, 16, solid_rgba(16, 16, [0, 255, 0, 255]));
    assert!(images.try_refresh_shown_in_place().is_some());
    let dirty_far = images.dirty_images();
    renderer.upload_images(&gpu.device, &gpu.queue, &mut images);
    renderer.next_instances(1, None, &instances);
    let planned_far = damage.plan_with_images_and_whole(
        renderer.last_instances(),
        &instances,
        size,
        clear,
        1,
        GlyphAtlas::of(&atlas),
        [0.0; 2],
        true,
        false,
        dirty_far.as_rects(),
    );
    let Plan::Part { draw, .. } = planned_far.plan else {
        panic!("disjoint Pixels update must plan partial damage");
    };
    renderer.prepare_ui(&gpu.device, &gpu.queue, &mut atlas, &instances, size);
    renderer.arm_damage_culled(&gpu.device, &gpu.queue, &instances, &draw, clear, size, OFFSCREEN_FORMAT, true);
    renderer.note_armed_dirty_image(&instances, planned_far.first_dirty_image);
    let mut enc = gpu.device.create_command_encoder(&Default::default());
    assert!(renderer.draw_armed(&mut enc, &view));
    assert_eq!(renderer.damage_drawn(), Ok(KeptDraw::Partial), "disjoint Pixels update must draw partial");
    readback.copy_from(&mut enc, &tex);
    renderer.submit(&gpu.queue, enc);
    let f2 = readback.read(&gpu.device);
    let far_c = pixel_at(&f2, size.0, 192, 52);
    assert!(far_c[1] > 200 && far_c[0] < 20 && far_c[2] < 20, "far image must update to green in partial pass, got {far_c:?}");

    // Frame 3: update `near_px` (painted BEFORE blur, inside blur's `+3σ` halo!) ->
    // `note_armed_dirty_image` must clamp blur prefix so `draw_armed` refuses partial with
    // `Err("backdrop blur")` and falls back cleanly to a whole-frame redraw!
    near_px.set(16, 16, solid_rgba(16, 16, [0, 255, 255, 255]));
    assert!(images.try_refresh_shown_in_place().is_some());
    let dirty_near = images.dirty_images();
    renderer.upload_images(&gpu.device, &gpu.queue, &mut images);
    renderer.next_instances(1, None, &instances);
    let planned_near = damage.plan_with_images_and_whole(
        renderer.last_instances(),
        &instances,
        size,
        clear,
        1,
        GlyphAtlas::of(&atlas),
        [0.0; 2],
        true,
        false,
        dirty_near.as_rects(),
    );
    let Plan::Part { draw, .. } = planned_near.plan else {
        panic!("near Pixels update outside blur quad still plans image rect before hazard check");
    };
    assert_eq!(planned_near.first_dirty_image, Some(1));
    renderer.prepare_ui(&gpu.device, &gpu.queue, &mut atlas, &instances, size);
    renderer.arm_damage_culled(&gpu.device, &gpu.queue, &instances, &draw, clear, size, OFFSCREEN_FORMAT, true);
    renderer.note_armed_dirty_image(&instances, planned_near.first_dirty_image);
    let mut enc = gpu.device.create_command_encoder(&Default::default());
    assert!(!renderer.draw_armed(&mut enc, &view), "blur halo overlap must refuse partial draw");
    assert_eq!(renderer.damage_drawn(), Err("backdrop blur"));
    renderer.draw_timed(&mut enc, &view, clear, None);
    readback.copy_from(&mut enc, &tex);
    renderer.submit(&gpu.queue, enc);
    let f3 = readback.read(&gpu.device);
    let near_c = pixel_at(&f3, size.0, 36, 36);
    assert!(near_c[1] > 200 && near_c[2] > 200 && near_c[0] < 20, "near image must update to cyan, got {near_c:?}");
}

#[test]
fn empty_atlas_after_invalidate_and_clear_stays_none_after_upload_images() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let mut images = ImageAtlas::default();

    // 1. Empty atlas invalidated during recovery must stay `DirtyImages::None` before and after upload.
    images.invalidate();
    assert_eq!(images.dirty_images(), crate::pixels::DirtyImages::None);
    renderer.upload_images(&gpu.device, &gpu.queue, &mut images);
    assert_eq!(images.dirty_images(), crate::pixels::DirtyImages::None);

    // 2. Clearing a populated atlas before the renderer has any pages must report `Whole` once,
    //    then drain cleanly back to `None` inside `upload_images`'s empty-atlas fast path.
    let px = Pixels::from_rgba(16, 16, solid_rgba(16, 16, [255, 64, 32, 255]));
    let _ = images.place(&px, [16.0, 16.0]).expect("place pixels");
    assert!(images.clear());
    assert_eq!(images.dirty_images(), crate::pixels::DirtyImages::Whole);
    renderer.upload_images(&gpu.device, &gpu.queue, &mut images);
    assert_eq!(
        images.dirty_images(),
        crate::pixels::DirtyImages::None,
        "empty-atlas upload_images fast path must clear dirty_whole so views are never trapped on Plan::All",
    );
}
#[test]
fn upload_images_disjoint_shelf_rect_preserves_sibling_cached_layer() {
    let Some(gpu) = Gpu::test_headless() else { return };
    rune_render_fx::layers::register_layer_effects();
    let size = (96u32, 64u32);
    let clear = [0.0, 0.0, 0.0, 1.0];
    let px_a = Pixels::from_rgba(16, 16, solid_rgba(16, 16, [255, 0, 0, 255]));
    let px_b = Pixels::from_rgba(16, 16, solid_rgba(16, 16, [0, 0, 255, 255]));
    let mut images = ImageAtlas::default();
    let placed_a = images.place(&px_a, [32.0, 32.0]).expect("place a");
    let placed_b = images.place(&px_b, [32.0, 32.0]).expect("place b");
    assert_eq!(placed_a.page, placed_b.page, "both 16x16 images share one shelf page");
    images.end_frame();

    let mut open = Instance::begin_layer([16.0, 16.0, 32.0, 32.0], NO_CLIP, LayerSpec::default());
    open.params[3] = 1.0;
    open.radii = pack_u64_f32(11);
    open.uv = pack_u64_f32(42);
    let img_a = Instance {
        rect: [16.0, 16.0, 32.0, 32.0],
        fill: [0.0, 0.0, 0.0, 1.0],
        params: [placed_a.page as f32, KIND_IMAGE, 0.0, 1.0],
        uv: placed_a.rect.map(|v| v as f32),
        clip: NO_CLIP,
        ..Instance::zeroed()
    };
    let elided = vec![open, Instance::end_layer()];
    let full = vec![open, img_a, Instance::end_layer()];

    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let mut atlas = crate::text::Atlas::new();
    let (tex, view) = render_target(&gpu, size);
    let readback = rune_staging::Readback::new(&gpu.device, "cache-disjoint-rb", size.0, size.1, 4);

    // Frame 1: upload both (switches atlas to Backing::Gpu) and populate cached layer for `px_a`.
    renderer.upload_images(&gpu.device, &gpu.queue, &mut images);
    renderer.prepare_ui(&gpu.device, &gpu.queue, &mut atlas, &full, size);
    assert!(renderer.layers_fx().has_pending_cache_renders());
    let mut enc = gpu.device.create_command_encoder(&Default::default());
    renderer.draw(&mut enc, &view, clear);
    readback.copy_from(&mut enc, &tex);
    renderer.submit(&gpu.queue, enc);
    let c1 = pixel_at(&readback.read(&gpu.device), size.0, 32, 32);
    assert!(c1[0] > 200 && c1[1] < 20 && c1[2] < 20, "frame 1 red, got {c1:?}");

    // Frame 2: update only sibling `px_b` on the same shelf page -> elided cache for `px_a` stays valid.
    px_b.set(16, 16, solid_rgba(16, 16, [0, 255, 255, 255]));
    assert!(images.try_refresh_shown_in_place().is_some());
    renderer.upload_images(&gpu.device, &gpu.queue, &mut images);
    renderer.prepare_ui(&gpu.device, &gpu.queue, &mut atlas, &elided, size);
    assert!(
        !renderer.layers_fx().has_pending_cache_renders(),
        "disjoint sibling shelf upload must not invalidate elided cached layer for px_a",
    );

    // Frame 3: direct disjoint rect invalidation keeps cache; overlapping rect invalidates it.
    renderer.layers.invalidate_caches_for_image_rect(placed_a.page, placed_b.rect);
    renderer.prepare_ui(&gpu.device, &gpu.queue, &mut atlas, &elided, size);
    assert!(!renderer.layers_fx().has_pending_cache_renders());
    renderer.layers.invalidate_caches_for_image_rect(
        placed_a.page,
        [placed_a.rect[0] + 15, placed_a.rect[1] + 15, 2, 2],
    );
    renderer.prepare_ui(&gpu.device, &gpu.queue, &mut atlas, &full, size);
    assert!(
        renderer.layers_fx().has_pending_cache_renders(),
        "overlapping shelf rect must invalidate cached layer for px_a",
    );
}
#[test]
fn elided_cached_layer_survives_33_disjoint_siblings_and_whole_page_invalidation_without_blank_frame() {
    let Some(gpu) = Gpu::test_headless() else { return };
    rune_render_fx::layers::register_layer_effects();
    let size = (96u32, 64u32);
    let clear = [0.0, 0.0, 0.0, 1.0];
    let px_a = Pixels::from_rgba(16, 16, solid_rgba(16, 16, [255, 0, 0, 255]));
    let siblings: Vec<Pixels> = (0..33)
        .map(|i| Pixels::from_rgba(16, 16, solid_rgba(16, 16, [0, 0, (40 + i * 5) as u8, 255])))
        .collect();
    let mut images = ImageAtlas::default();
    let placed_a = images.place(&px_a, [32.0, 32.0]).expect("place a");
    for s in &siblings {
        let ps = images.place(s, [16.0, 16.0]).expect("place sibling");
        assert_eq!(ps.page, placed_a.page, "all 34 16x16 images share one 1024-wide shelf row");
    }
    images.end_frame();

    let mut open = Instance::begin_layer([16.0, 16.0, 32.0, 32.0], NO_CLIP, LayerSpec::default());
    open.params[3] = 1.0;
    open.radii = pack_u64_f32(12);
    open.uv = pack_u64_f32(77);
    let img_a = Instance {
        rect: [16.0, 16.0, 32.0, 32.0],
        fill: [0.0, 0.0, 0.0, 1.0],
        params: [placed_a.page as f32, KIND_IMAGE, 0.0, 1.0],
        uv: placed_a.rect.map(|v| v as f32),
        clip: NO_CLIP,
        ..Instance::zeroed()
    };
    let full = vec![open, img_a, Instance::end_layer()];
    let elided = vec![open, Instance::end_layer()];

    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let mut atlas = crate::text::Atlas::new();
    let (tex, view) = render_target(&gpu, size);
    let readback = rune_staging::Readback::new(&gpu.device, "cache-33-rb", size.0, size.1, 4);
    let draw_center = |ren: &mut Renderer| -> [u8; 4] {
        let mut enc = gpu.device.create_command_encoder(&Default::default());
        ren.draw(&mut enc, &view, clear);
        readback.copy_from(&mut enc, &tex);
        ren.submit(&gpu.queue, enc);
        pixel_at(&readback.read(&gpu.device), size.0, 32, 32)
    };

    // Frame 1: upload all 34 images and populate the cached layer for `px_a`.
    renderer.upload_images(&gpu.device, &gpu.queue, &mut images);
    renderer.prepare_ui(&gpu.device, &gpu.queue, &mut atlas, &full, size);
    assert!(renderer.layers_fx().has_pending_cache_renders());
    let c1 = draw_center(&mut renderer);
    assert!(c1[0] > 200 && c1[1] < 20 && c1[2] < 20, "frame 1 red, got {c1:?}");

    // Frame 2: update all 33 disjoint siblings in one upload (exceeding the 32-rect inline cap).
    for (i, s) in siblings.iter().enumerate() {
        s.set(16, 16, solid_rgba(16, 16, [0, (60 + i * 5) as u8, 255, 255]));
    }
    assert!(images.try_refresh_shown_in_place().is_some());
    renderer.upload_images(&gpu.device, &gpu.queue, &mut images);
    renderer.prepare_ui(&gpu.device, &gpu.queue, &mut atlas, &elided, size);
    assert!(!renderer.layers_fx().has_pending_cache_renders(), "33 disjoint uploads must not invalidate");
    let c2 = draw_center(&mut renderer);
    assert!(c2[0] > 200 && c2[1] < 20 && c2[2] < 20, "frame 2 after 33 disjoint updates must stay red, got {c2:?}");

    // Frame 3: forced whole-page invalidation while elided must still composite the prior baked
    // texture (no blank flash) and evict node 12 from `resident_caches` so frame 4 re-emits it.
    renderer.layers.invalidate_caches_for_image_page(placed_a.page);
    renderer.prepare_ui(&gpu.device, &gpu.queue, &mut atlas, &elided, size);
    assert!(!atlas.resident_caches.contains_key(&12), "evicted from resident_caches for next frame");
    let c3 = draw_center(&mut renderer);
    assert!(c3[0] > 200 && c3[1] < 20 && c3[2] < 20, "frame 3 whole-page invalidation must not flash blank, got {c3:?}");

    // Frame 4: full emission re-rasterizes cleanly and re-registers residency.
    px_a.set(16, 16, solid_rgba(16, 16, [0, 255, 0, 255]));
    assert!(images.try_refresh_shown_in_place().is_some());
    renderer.upload_images(&gpu.device, &gpu.queue, &mut images);
    renderer.prepare_ui(&gpu.device, &gpu.queue, &mut atlas, &full, size);
    assert!(renderer.layers_fx().has_pending_cache_renders());
    let c4 = draw_center(&mut renderer);
    assert!(c4[0] < 20 && c4[1] > 200 && c4[2] < 20, "frame 4 refreshed to green, got {c4:?}");
    assert!(atlas.resident_caches.contains_key(&12));
}
#[test]
fn tiled_cached_layer_borrows_stale_tile_once_without_wake_loop_and_recovers() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use rune_render_fx::layers::Disposition;

    let Some(gpu) = Gpu::test_headless() else { return };
    rune_render_fx::layers::register_layer_effects();
    let vp = (320u32, 320u32);
    let clear = [0.0, 0.0, 0.0, 1.0];
    let px = Pixels::from_rgba(16, 16, solid_rgba(16, 16, [255, 0, 0, 255]));
    let mut images = ImageAtlas::default();
    let placed = images.place(&px, [128.0, 128.0]).expect("place tiled image");
    images.end_frame();

    let rect = [0.0, 0.0, 5000.0, 5000.0];
    let mut open = Instance::begin_layer(rect, [0.0, 0.0, 256.0, 256.0], LayerSpec::default());
    open.params[3] = 1.0;
    open.radii = pack_u64_f32(77);
    open.uv = pack_u64_f32(1);
    let img = Instance {
        rect: [0.0, 0.0, 128.0, 128.0],
        fill: [0.0, 0.0, 0.0, 1.0],
        params: [placed.page as f32, KIND_IMAGE, 0.0, 1.0],
        uv: placed.rect.map(|v| v as f32),
        clip: NO_CLIP,
        ..Instance::zeroed()
    };
    let full = vec![open, img, Instance::end_layer()];
    let elided = vec![open, Instance::end_layer()];

    let wakes = Arc::new(AtomicUsize::new(0));
    let wakes_cb = Arc::clone(&wakes);
    let wake = rune_core::live::Wake::new(Arc::new(move || {
        wakes_cb.fetch_add(1, Ordering::Relaxed);
    }));

    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    renderer.set_cache_budget(16 * 1024 * 1024);
    renderer.frame_wake = Some(Arc::clone(&wake));
    let mut atlas = crate::text::Atlas::new();
    let (tex, view) = render_target(&gpu, vp);
    let readback = rune_staging::Readback::new(&gpu.device, "tiled-borrow-rb", vp.0, vp.1, 4);
    let draw_sample = |ren: &mut Renderer| -> [u8; 4] {
        let mut enc = gpu.device.create_command_encoder(&Default::default());
        ren.draw(&mut enc, &view, clear);
        readback.copy_from(&mut enc, &tex);
        ren.submit(&gpu.queue, enc);
        pixel_at(&readback.read(&gpu.device), vp.0, 64, 64)
    };

    // Frame 1: populate tiled cache with red pixels and submit so the tile is confirmed.
    renderer.upload_images(&gpu.device, &gpu.queue, &mut images);
    renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &full, vp);
    assert!(matches!(renderer.layers_fx().planner.dispositions[0], Disposition::Tiled { .. }));
    let c1 = draw_sample(&mut renderer);
    assert!(c1[0] > 200 && c1[1] < 20 && c1[2] < 20, "frame 1 tiled red, got {c1:?}");
    renderer.sync_resident_caches(&mut atlas.resident_caches);
    renderer.sync_resident_cache_tiles(&mut atlas.resident_cache_tiles);
    assert_eq!(atlas.resident_caches.get(&77), Some(&1));
    assert!(atlas.resident_cache_tiles.contains_key(&77));
    let _ = wake.take_visible();
    wakes.store(0, Ordering::Relaxed);

    // Frame 2: invalidate page while marker-only -> borrows tile once (no blank flash), drops
    // residency, and fires `frame_wake` once.
    renderer.layers.invalidate_caches_for_image_page(placed.page);
    renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &elided, vp);
    assert!(!renderer.layers_fx().tiled.active.is_empty(), "frame 2 borrows prior tile");
    assert!(!atlas.resident_caches.contains_key(&77));
    assert!(!atlas.resident_cache_tiles.contains_key(&77));
    assert_eq!(wakes.load(Ordering::Relaxed), 1, "frame 2 requests exactly one wake");
    assert!(wake.take_visible(), "frame_wake latch was set on frame 2");
    let c2 = draw_sample(&mut renderer);
    assert!(c2[0] > 200 && c2[1] < 20 && c2[2] < 20, "frame 2 borrowed tile must stay red, got {c2:?}");

    // Frame 3: 2nd consecutive marker-only prepare must NOT re-borrow or wake again.
    renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &elided, vp);
    assert!(renderer.layers_fx().tiled.active.is_empty(), "frame 3 must not re-borrow stale tile");
    assert!(renderer.layers_fx().tiled.retained.is_empty(), "consumed stale tile must not linger");
    assert_eq!(wakes.load(Ordering::Relaxed), 1, "frame 3 must not loop frame_wake");
    assert!(!wake.visible_pending());
    let _ = draw_sample(&mut renderer);

    // Frame 4: full re-emit after updating pixels to green re-rasterizes cleanly.
    px.set(16, 16, solid_rgba(16, 16, [0, 255, 0, 255]));
    assert!(images.try_refresh_shown_in_place().is_some());
    renderer.upload_images(&gpu.device, &gpu.queue, &mut images);
    renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &full, vp);
    assert!(renderer.layers_fx().has_pending_cache_renders());
    let c4 = draw_sample(&mut renderer);
    assert!(c4[0] < 20 && c4[1] > 200 && c4[2] < 20, "frame 4 refreshed to green, got {c4:?}");
    renderer.sync_resident_caches(&mut atlas.resident_caches);
    renderer.sync_resident_cache_tiles(&mut atlas.resident_cache_tiles);
    assert_eq!(atlas.resident_caches.get(&77), Some(&1));
    assert!(atlas.resident_cache_tiles.contains_key(&77));
}

#[test]
fn invalidated_monolithic_cache_reclaims_target_into_spare_without_accumulating() {
    let Some(gpu) = Gpu::test_headless() else { return };
    rune_render_fx::layers::register_layer_effects();
    let size = (96u32, 64u32);
    let clear = [0.0, 0.0, 0.0, 1.0];
    let px = Pixels::from_rgba(16, 16, solid_rgba(16, 16, [255, 0, 0, 255]));
    let mut images = ImageAtlas::default();
    let placed = images.place(&px, [32.0, 32.0]).expect("place");
    images.end_frame();

    let mut open = Instance::begin_layer([16.0, 16.0, 32.0, 32.0], NO_CLIP, LayerSpec::default());
    open.params[3] = 1.0;
    open.radii = pack_u64_f32(88);
    open.uv = pack_u64_f32(5);
    let img = Instance {
        rect: [16.0, 16.0, 32.0, 32.0],
        fill: [0.0, 0.0, 0.0, 1.0],
        params: [placed.page as f32, KIND_IMAGE, 0.0, 1.0],
        uv: placed.rect.map(|v| v as f32),
        clip: NO_CLIP,
        ..Instance::zeroed()
    };
    let full = vec![open, img, Instance::end_layer()];

    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let mut atlas = crate::text::Atlas::new();
    let (_tex, view) = render_target(&gpu, size);

    renderer.upload_images(&gpu.device, &gpu.queue, &mut images);
    renderer.prepare_ui(&gpu.device, &gpu.queue, &mut atlas, &full, size);
    let mut enc = gpu.device.create_command_encoder(&Default::default());
    renderer.draw(&mut enc, &view, clear);
    renderer.submit(&gpu.queue, enc);
    let initial_allocs = renderer.layers_fx().allocations;

    for i in 0..6u8 {
        px.set(16, 16, solid_rgba(16, 16, [i * 40, 255 - i * 40, 0, 255]));
        assert!(images.try_refresh_shown_in_place().is_some());
        renderer.upload_images(&gpu.device, &gpu.queue, &mut images);
        renderer.prepare_ui(&gpu.device, &gpu.queue, &mut atlas, &full, size);
        let mut enc = gpu.device.create_command_encoder(&Default::default());
        renderer.draw(&mut enc, &view, clear);
        renderer.submit(&gpu.queue, enc);
        assert!(renderer.layers_fx().retained.is_empty(), "iter {i}: invalidated target must not linger in retained");
        assert_eq!(renderer.layers_fx().allocations, initial_allocs, "iter {i}: invalidated target must be reused from spare");
    }
}
