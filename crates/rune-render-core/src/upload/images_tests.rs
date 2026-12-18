use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use bytemuck::Zeroable;
use rune_text::Atlas;

use crate::draw::compact_glyph::{
    CompactGlyphBuilding, CompactGlyphPlan, CompactGlyphState, CompactLifecycleEvent,
};
use crate::{
    ImageAtlas, Instance, KIND_EFFECT, KIND_IMAGE, KIND_RECT, NO_CLIP, OFFSCREEN_FORMAT, Offscreen,
    Renderer,
};

static BUDGET_TEST_LOCK: Mutex<()> = Mutex::new(());

struct GpuBudgetGuard {
    _lock: MutexGuard<'static, ()>,
}

impl GpuBudgetGuard {
    fn activate(resident: u64) -> Self {
        let lock = BUDGET_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        rune_image::ImageCache::set_gpu_budget(Some(rune_image::GpuBudget {
            resident,
            volatile: 0,
        }));
        Self { _lock: lock }
    }
}

impl Drop for GpuBudgetGuard {
    fn drop(&mut self) {
        rune_image::ImageCache::set_gpu_budget(None);
    }
}

fn test_device_and_queue() -> Option<(rune_gpu::Device, rune_gpu::Queue)> {
    test_device_and_queue_with(rune_gpu::Features::empty())
}

fn test_device_and_queue_with(
    required_features: rune_gpu::Features,
) -> Option<(rune_gpu::Device, rune_gpu::Queue)> {
    let desc = rune_gpu::DeviceDescriptor { required_features, ..Default::default() };
    let instance = rune_gpu::Instance::new(rune_gpu::InstanceDescriptor::new_without_display_handle());
    if let Ok(adapter) =
        rune_core::task::block_on(instance.request_adapter(&rune_gpu::RequestAdapterOptions::default()))
        && adapter.features().contains(required_features)
        && let Ok(pair) = rune_core::task::block_on(adapter.request_device(&desc))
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
        if !adapter.features().contains(required_features) {
            return None;
        }
        rune_core::task::block_on(adapter.request_device(&desc)).ok()
    }
    #[cfg(not(feature = "test-gpu-noop"))]
    {
        None
    }
}

#[test]
fn give_back_all_under_active_gpu_budget_resets_drawn_buffers_while_pruning_images() {
    let Some((device, queue)) = test_device_and_queue() else {
        return;
    };
    let budget = GpuBudgetGuard::activate(64 << 20);
    assert!(rune_image::gpu_budget_active());

    let mut renderer = Renderer::new(&device, OFFSCREEN_FORMAT);
    let mut atlas = Atlas::new();
    let mut images = ImageAtlas::default();

    // Upload a live image page so we verify give_back(true) prunes rather than wipes it.
    let pixels = rune_image::Pixels::from_rgba(64, 64, vec![255u8; 64 * 64 * 4]);
    assert!(images.place(&pixels, [64.0, 64.0]).is_some());
    renderer.upload_images(&device, &queue, &mut images);
    assert!(renderer.has_images());

    // Prepare an oversized frame (>= 4x the 256-slot floor) with an effect slot.
    let mut instances: Vec<Instance> = (0..2_047)
        .map(|i| Instance {
            rect: [(i % 64) as f32, (i / 64) as f32, 8.0, 8.0],
            fill: [1.0, 0.0, 0.0, 1.0],
            params: [0.0, KIND_RECT, 0.0, 0.0],
            clip: NO_CLIP,
            ..Zeroable::zeroed()
        })
        .collect();
    instances.push(Instance {
        rect: [0.0, 0.0, 16.0, 16.0],
        params: [0.0, KIND_EFFECT, 0.0, 0.0],
        clip: NO_CLIP,
        ..Zeroable::zeroed()
    });
    renderer.prepare_ui(&device, &queue, &mut atlas, &instances, (256, 256));
    renderer.uploads.first_layer = Some(0);
    assert_eq!(renderer.count, 2_048);
    assert!(renderer.instances.capacity() >= 2_048);
    assert!(!renderer.image_batches.is_empty());
    assert!(!renderer.effects.is_empty());
    assert!(renderer.uploads.batched);
    assert_eq!(renderer.uploads.first_layer, Some(0));

    // Transition compact_glyphs out of Inactive so we prove give_back(true) resets it.
    let cancel = Arc::new(AtomicBool::new(false));
    let effects = renderer.compact_glyphs.step(CompactLifecycleEvent::BuildStarted(Box::new(
        CompactGlyphBuilding::test_stub(CompactGlyphPlan::default(), Arc::clone(&cancel)),
    )));
    assert!(effects.into_iter().next().is_none());
    assert!(renderer.compact_glyphs.is_building());

    // Hidden-window give_back(true) with gpu_budget_active() == true tears down all drawn
    // frame buffers and shrinks the oversized instance buffer while keeping live budgeted
    // ImageAtlas textures resident.
    let mut resident = HashMap::new();
    let _ = renderer.give_back(true, &mut resident, &images);
    assert_eq!(renderer.count, 0);
    assert!(matches!(renderer.compact_glyphs, CompactGlyphState::Inactive(_)));
    assert!(cancel.load(Ordering::Acquire));
    assert!(renderer.image_batches.is_empty());
    assert!(renderer.effects.is_empty());
    assert!(!renderer.uploads.batched);
    assert!(renderer.uploads.first_layer.is_none());
    assert_eq!(renderer.instances.capacity(), 256);
    assert!(
        renderer.has_images(),
        "give_back(true) under active GPU budget must prune rather than wipe live images"
    );

    // Once the GPU budget is disabled, give_back(true) falls back to full clear_images().
    drop(budget);
    assert!(!rune_image::gpu_budget_active());
    let _ = renderer.give_back(true, &mut resident, &images);
    assert!(!renderer.has_images());
}

#[test]
fn worker_evict_unshown_for_device_drops_only_unshown_slots() {
    let _lock = BUDGET_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let Some((device, queue)) = test_device_and_queue() else {
        return;
    };
    let key = crate::DeviceKey::next();
    let lost = Arc::new(AtomicBool::new(false));
    let _guard = crate::upload::worker::ImageUploadGuard::register(&device, &queue, key, lost);
    let dev_key = key.as_u64();

    let cache = rune_image::ImageCache::new(Arc::new(|| {}));
    let w = rune_image::STANDALONE_IMAGE_THRESHOLD + 64;
    let shown = cache.rgba(w, 64, vec![200u8; w as usize * 64 * 4]);
    let offscreen = cache.rgba(w, 64, vec![50u8; w as usize * 64 * 4]);
    assert_eq!(shown.wait(), Ok([w, 64]));
    assert_eq!(offscreen.wait(), Ok([w, 64]));
    shown.warm();
    offscreen.warm();

    let deadline = rune_core::time::now() + std::time::Duration::from_secs(5);
    while !(shown.is_resident_on(dev_key) && offscreen.is_resident_on(dev_key)) {
        assert!(
            rune_core::time::now() < deadline,
            "warmed standalone images must become resident"
        );
        std::thread::yield_now();
    }

    let mut atlas = ImageAtlas::default();
    atlas.set_backing(rune_image::pixels::Backing::Gpu);
    atlas.set_gpu_device_key(Some(dev_key));
    assert!(atlas.place(shown.pixels(), [w as f32, 64.0]).is_some());
    atlas.end_frame();

    let keep = atlas.active_gpu_slot_ptrs();
    let now = rune_core::time::now();
    // Recently uploaded/touched texture in another window (< REST_EVICT_STALE_AGE) is preserved.
    assert!(!crate::upload::worker::evict_stale_for_device(
        dev_key,
        &keep,
        now,
        crate::upload::worker::REST_EVICT_STALE_AGE,
    ));
    assert!(offscreen.is_resident_on(dev_key), "fresh sibling-window texture must stay warm");

    // Once strictly stale (>= REST_EVICT_STALE_AGE), unshown texture evicts while shown stays.
    let later = now + crate::upload::worker::REST_EVICT_STALE_AGE + std::time::Duration::from_secs(1);
    assert!(crate::upload::worker::evict_stale_for_device(
        dev_key,
        &keep,
        later,
        crate::upload::worker::REST_EVICT_STALE_AGE,
    ));
    assert!(
        shown.is_resident_on(dev_key),
        "shown standalone texture must stay resident across rest"
    );
    assert!(
        !offscreen.is_resident_on(dev_key),
        "stale unshown standalone texture must evict on rest"
    );

    // A single oversized texture exceeding max_bytes must never self-evict on publish.
    crate::upload::worker::set_resident_budget_for_test(dev_key, 8, 1);
    let huge = cache.rgba(w, 64, vec![99u8; w as usize * 64 * 4]);
    assert_eq!(huge.wait(), Ok([w, 64]));
    huge.warm();
    let huge_deadline = rune_core::time::now() + std::time::Duration::from_secs(5);
    while !huge.is_resident_on(dev_key) {
        assert!(
            rune_core::time::now() < huge_deadline,
            "single oversized texture must stay resident and never self-evict"
        );
        std::thread::yield_now();
    }
}

#[test]
fn standalone_upload_mip_dimensions_matches_chain_without_materializing() {
    let _lock = BUDGET_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let cache = rune_image::ImageCache::new(Arc::new(|| {}));
    // 600 × 300 exceeds STANDALONE_IMAGE_THRESHOLD (512) while staying <= 512 × 512 pixels, so
    // opaque sub-mips remain lazy and decoded_bytes proves mip_dimensions does not trigger them.
    let w = 600u32;
    let h = 300u32;
    let img = cache.rgba(w, h, vec![255u8; w as usize * h as usize * 4]);
    assert_eq!(img.wait(), Ok([w, h]));
    let bytes_before = img.decoded_bytes();
    assert_eq!(bytes_before, w as usize * h as usize * 4);

    let mut atlas = ImageAtlas::default();
    let placed = atlas.place(img.pixels(), [w as f32, h as f32]).expect("place standalone");
    let upload = atlas.take_standalone_upload(placed.page).expect("standalone upload");
    assert_eq!(upload.size(), [w, h]);
    let count = upload.mip_count();
    assert_eq!(count, 10);

    let mut ew = w;
    let mut eh = h;
    for lv in 0..count {
        assert_eq!(upload.mip_dimensions(lv), Some((ew, eh)), "mip {lv}");
        ew = (ew / 2).max(1);
        eh = (eh / 2).max(1);
    }
    assert_eq!(upload.mip_dimensions(count), None);
    assert_eq!(upload.mip_dimensions(count + 4), None);
    assert_eq!(
        img.decoded_bytes(),
        bytes_before,
        "mip_dimensions must not materialize deferred sub-mips"
    );
}

#[test]
fn external_standalone_image_texture_sets_render_attachment_and_plain_view_format() {
    let Some((device, _queue)) = test_device_and_queue() else {
        return;
    };
    let expected_usage = rune_gpu::TextureUsages::TEXTURE_BINDING
        | rune_gpu::TextureUsages::COPY_DST
        | rune_gpu::TextureUsages::RENDER_ATTACHMENT;
    let expected_views = crate::pipelines::descriptors::plain_view_formats(
        &device,
        rune_gpu::TextureFormat::Rgba8UnormSrgb,
    );

    for requested_mips in [1u32, 4u32] {
        let tex = Renderer::external_standalone_image_texture(&device, 64, 32, requested_mips);
        assert_eq!(tex.format(), rune_gpu::TextureFormat::Rgba8UnormSrgb);
        assert_eq!(tex.mip_level_count(), requested_mips);
        assert_eq!(
            tex.usage(),
            expected_usage,
            "external standalone texture must include RENDER_ATTACHMENT even when mips={requested_mips}"
        );
        if let Some(&plain_fmt) = expected_views.first() {
            assert_eq!(plain_fmt, rune_gpu::TextureFormat::Rgba8Unorm);
            let view = tex.create_view(&rune_gpu::TextureViewDescriptor {
                format: Some(plain_fmt),
                base_mip_level: 0,
                mip_level_count: Some(1),
                ..Default::default()
            });
            drop(view);
        }
    }

    // Native standalone_image_texture must keep RENDER_ATTACHMENT off so Apple Silicon Metal stays
    // in MTLStorageMode::Shared.
    let native = Renderer::standalone_image_texture(
        &device,
        rune_gpu::TextureFormat::Rgba8UnormSrgb,
        64,
        32,
        4,
    );
    assert_eq!(
        native.usage(),
        rune_gpu::TextureUsages::TEXTURE_BINDING | rune_gpu::TextureUsages::COPY_DST
    );
    assert!(!native.usage().contains(rune_gpu::TextureUsages::RENDER_ATTACHMENT));
}

#[test]
fn multi_mip_standalone_sync_then_worker_adoption_preserves_ref_count_and_single_vram_copy() {
    let _lock = BUDGET_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let Some((device, queue)) = test_device_and_queue() else {
        return;
    };
    let mut renderer = Renderer::new(&device, OFFSCREEN_FORMAT);
    let mut images = ImageAtlas::default();

    let cache = rune_image::ImageCache::new(Arc::new(|| {}));
    let side = rune_image::STANDALONE_IMAGE_THRESHOLD + 64;
    let img = cache.rgba(side, side, vec![180u8; side as usize * side as usize * 4]);
    assert_eq!(img.wait(), Ok([side, side]));

    let p0 = images.place(img.pixels(), [side as f32, side as f32]).expect("place mip 0");
    let half = (side / 2) as f32;
    let p1 = images.place(img.pixels(), [half, half]).expect("place mip 1");
    let quarter = (side / 4) as f32;
    let p2 = images.place(img.pixels(), [quarter, quarter]).expect("place mip 2");
    assert_ne!(p0.page, p1.page, "distinct mip levels must occupy distinct pages");
    assert_ne!(p1.page, p2.page, "distinct mip levels must occupy distinct pages");
    assert_ne!(p0.page, p2.page, "distinct mip levels must occupy distinct pages");
    let meta0 = images.pages[p0.page].standalone_meta().expect("standalone mip 0");
    let meta1 = images.pages[p1.page].standalone_meta().expect("standalone mip 1");
    let meta2 = images.pages[p2.page].standalone_meta().expect("standalone mip 2");
    assert_eq!(meta0.source_id, meta1.source_id);
    assert_eq!(meta0.source_id, meta2.source_id);
    assert_ne!(meta0.mip_level, meta1.mip_level);
    assert_ne!(meta1.mip_level, meta2.mip_level);
    let source_id = meta0.source_id;

    renderer.upload_images(&device, &queue, &mut images);
    let sync_tex = renderer
        .uploads
        .block_images
        .standalone_textures
        .get(&source_id)
        .map(|st| {
            assert_eq!(st.ref_count, 3);
            st.texture.clone_handle()
        })
        .expect("sync standalone texture entry");
    let sync_bytes = crate::residency::texture_logical_bytes(&sync_tex);
    assert_eq!(renderer.image_texture_count(), 1);
    assert_eq!(renderer.image_texture_bytes(), sync_bytes);

    let key = crate::DeviceKey::next();
    renderer.set_device_key(key);
    let lost = Arc::new(AtomicBool::new(false));
    let _guard = crate::upload::worker::ImageUploadGuard::register(&device, &queue, key, lost);
    let dev_key = key.as_u64();
    img.warm();
    let deadline = rune_core::time::now() + std::time::Duration::from_secs(5);
    while !img.is_resident_on(dev_key) {
        assert!(
            rune_core::time::now() < deadline,
            "warmed standalone image must publish a worker texture handle"
        );
        std::thread::yield_now();
    }
    let worker_tex = images
        .page_gpu_handle(p0.page, dev_key)
        .expect("worker gpu handle")
        .downcast::<crate::upload::worker::UploadedImageTexture>()
        .map_err(|_| "unexpected worker handle type")
        .expect("UploadedImageTexture")
        .texture
        .clone();
    assert!(worker_tex != sync_tex, "worker upload should allocate a distinct texture handle");
    let worker_bytes = crate::residency::texture_logical_bytes(&worker_tex);

    let mut dropped_or_replaced = false;
    let retry = renderer.upload_standalone_page(
        &device,
        &queue,
        &mut images,
        p0.page,
        meta0,
        Some(dev_key),
        false,
        &mut dropped_or_replaced,
    );
    assert!(!retry);
    assert!(dropped_or_replaced, "adopting worker handle must replace sync texture and migrate siblings");

    let (worker_base_mip, worker_mip_count, worker_format) = {
        let st = renderer
            .uploads
            .block_images
            .standalone_textures
            .get(&source_id)
            .expect("shared standalone entry preserved");
        assert_eq!(st.ref_count, 3);
        assert!(
            st.texture.as_ref() == &worker_tex,
            "resident worker texture must be adopted so only one native VRAM copy remains"
        );
        (st.base_mip, st.mip_count, st.format)
    };
    for (page, meta) in [(p0.page, meta0), (p1.page, meta1), (p2.page, meta2)] {
        assert!(
            renderer.images[page].as_ref().is_some_and(|(t, _)| t.as_ref() == &worker_tex),
            "page {page} (mip {}) must bind the adopted worker texture",
            meta.mip_level
        );
        assert_eq!(renderer.uploads.block_images.mip_levels[page], meta.mip_level - worker_base_mip);
    }
    assert_eq!(renderer.image_texture_count(), 1);
    assert_eq!(renderer.image_texture_bytes(), worker_bytes);

    // Re-adopting the exact same worker handle on a sibling is a no-op.
    let mut dropped_same = false;
    let retry_same = renderer.upload_standalone_page(
        &device,
        &queue,
        &mut images,
        p1.page,
        meta1,
        Some(dev_key),
        false,
        &mut dropped_same,
    );
    assert!(!retry_same);
    assert!(!dropped_same);

    // A duplicate synchronous upload must not replace the already-adopted worker texture.
    let dup_sync = Renderer::standalone_image_texture(
        &device,
        worker_format,
        worker_tex.width(),
        worker_tex.height(),
        worker_mip_count,
    );
    let mut dropped_dup = false;
    let (kept, _, prior_replaced) = renderer
        .ensure_shared_standalone_entry(
            &device,
            &images,
            p0.page,
            source_id,
            meta0.mip_level,
            dup_sync,
            meta0.generation,
            meta0.gpu_alloc_id,
            worker_format,
            worker_base_mip,
            worker_mip_count,
            false,
            &mut dropped_dup,
        )
        .expect("duplicate sync keeps adopted worker entry");
    assert!(kept == worker_tex);
    assert!(!prior_replaced);
    assert!(!dropped_dup);
    assert_eq!(renderer.image_texture_count(), 1);

    assert!(renderer.unbind_image_page(p0.page, &images));
    assert_eq!(
        renderer.uploads.block_images.standalone_textures.get(&source_id).map(|e| e.ref_count),
        Some(2)
    );
    assert!(renderer.unbind_image_page(p1.page, &images));
    assert_eq!(
        renderer.uploads.block_images.standalone_textures.get(&source_id).map(|e| e.ref_count),
        Some(1)
    );
    assert!(renderer.unbind_image_page(p2.page, &images));
    assert!(!renderer.uploads.block_images.standalone_textures.contains_key(&source_id));
    assert_eq!(renderer.image_texture_count(), 0);
    assert_eq!(renderer.image_texture_bytes(), 0);
}

#[test]
fn standalone_generation_reload_unbinds_stale_sibling_mip_immediately() {
    let _lock = BUDGET_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let Some((device, queue)) = test_device_and_queue() else {
        return;
    };
    let mut renderer = Renderer::new(&device, OFFSCREEN_FORMAT);
    let mut images = ImageAtlas::default();

    let cache = rune_image::ImageCache::new(Arc::new(|| {}));
    let side = rune_image::STANDALONE_IMAGE_THRESHOLD + 64;
    let img = cache.rgba(side, side, vec![120u8; side as usize * side as usize * 4]);
    assert_eq!(img.wait(), Ok([side, side]));

    let mip_hi = images.place(img.pixels(), [side as f32, side as f32]).expect("place mip 0");
    let quarter = (side / 4) as f32;
    let mip_lo = images.place(img.pixels(), [quarter, quarter]).expect("place lower mip");
    assert_ne!(mip_hi.page, mip_lo.page);
    let meta_hi = images.pages[mip_hi.page].standalone_meta().expect("standalone mip 0");
    let source_id = meta_hi.source_id;

    renderer.upload_images(&device, &queue, &mut images);
    let gen1_tex = renderer
        .uploads
        .block_images
        .standalone_textures
        .get(&source_id)
        .expect("gen 1 entry")
        .texture
        .clone_handle();
    assert_eq!(
        renderer.uploads.block_images.standalone_textures.get(&source_id).map(|e| e.ref_count),
        Some(2)
    );

    let mut reloaded_meta = meta_hi;
    reloaded_meta.generation = meta_hi.generation + 1;
    let mut dropped_or_replaced = false;
    let retry = renderer.upload_standalone_page(
        &device,
        &queue,
        &mut images,
        mip_hi.page,
        reloaded_meta,
        None,
        false,
        &mut dropped_or_replaced,
    );
    assert!(!retry);
    assert!(dropped_or_replaced);

    assert!(renderer.images[mip_lo.page].is_none(), "stale sibling mip must be unbound immediately");
    assert!(renderer.uploads.block_images.keys[mip_lo.page].is_none());
    assert!(renderer.uploads.block_images.page_kinds[mip_lo.page].is_none());

    let st = renderer
        .uploads
        .block_images
        .standalone_textures
        .get(&source_id)
        .expect("gen 2 entry");
    assert_eq!(st.generation, reloaded_meta.generation);
    assert_eq!(st.ref_count, 1);
    assert!(st.texture.as_ref() != &gen1_tex, "generation reload must install a fresh texture");
    assert!(
        renderer.images[mip_hi.page]
            .as_ref()
            .is_some_and(|(t, _)| t.as_ref() == st.texture.as_ref())
    );
    assert_eq!(renderer.image_texture_count(), 1);
}

#[test]
fn oversized_unmapped_mip_request_leaves_zero_orphan_standalone_textures() {
    let _lock = BUDGET_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let Some((device, queue)) = test_device_and_queue() else {
        return;
    };
    let mut renderer = Renderer::new(&device, OFFSCREEN_FORMAT);
    let mut images = ImageAtlas::default();

    let cache = rune_image::ImageCache::new(Arc::new(|| {}));
    let side = rune_image::STANDALONE_IMAGE_THRESHOLD + 64;
    let img = cache.rgba(side, side, vec![90u8; side as usize * side as usize * 4]);
    assert_eq!(img.wait(), Ok([side, side]));

    let placed = images.place(img.pixels(), [side as f32, side as f32]).expect("place standalone");
    let mut meta = images.pages[placed.page].standalone_meta().expect("standalone meta");
    let source_id = meta.source_id;
    super::super::hooks::sync_image_page_vectors(&mut renderer, images.pages.len());

    meta.mip_level = meta.mip_count + 4;
    let mut dropped_or_replaced = false;
    let retry = renderer.upload_standalone_page(
        &device,
        &queue,
        &mut images,
        placed.page,
        meta,
        None,
        true,
        &mut dropped_or_replaced,
    );
    assert!(!retry);
    assert!(renderer.images[placed.page].is_none());
    assert!(
        !renderer.uploads.block_images.standalone_textures.contains_key(&source_id),
        "unmapped mip request must not insert a ref_count == 0 orphan entry"
    );
    assert_eq!(renderer.image_texture_count(), 0);

    let probe = Renderer::standalone_image_texture(
        &device,
        rune_gpu::TextureFormat::Rgba8UnormSrgb,
        16,
        16,
        2,
    );
    assert!(
        renderer
            .ensure_shared_standalone_entry(
                &device,
                &images,
                placed.page,
                source_id,
                0,
                probe.clone(),
                1,
                0,
                rune_gpu::TextureFormat::Rgba8UnormSrgb,
                0,
                0,
                false,
                &mut dropped_or_replaced,
            )
            .is_none()
    );
    assert!(
        renderer
            .ensure_shared_standalone_entry(
                &device,
                &images,
                placed.page,
                source_id,
                u32::MAX,
                probe.clone(),
                1,
                0,
                rune_gpu::TextureFormat::Rgba8UnormSrgb,
                u32::MAX,
                2,
                false,
                &mut dropped_or_replaced,
            )
            .is_none()
    );
    assert!(renderer.uploads.block_images.standalone_textures.is_empty());

    renderer.clear_images();
    renderer.uploads.block_images.standalone_textures.insert(
        source_id,
        super::super::compressed::BlockGpuTexture {
            texture: probe.into(),
            generation: 1,
            alloc_id: 0,
            format: rune_gpu::TextureFormat::Rgba8UnormSrgb,
            base_mip: 0,
            mip_count: 2,
            ref_count: 0,
        },
    );
    assert!(renderer.prune_images(&ImageAtlas::default()));
    assert!(renderer.uploads.block_images.standalone_textures.is_empty());
}

#[test]
fn disabling_gpu_budget_alloc_id_zero_rebind_leaves_no_orphan_textures() {
    let _lock = BUDGET_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let Some((device, queue)) = test_device_and_queue_with(rune_gpu::Features::TEXTURE_COMPRESSION_BC)
        .or_else(test_device_and_queue)
    else {
        return;
    };
    let mut renderer = Renderer::new(&device, OFFSCREEN_FORMAT);
    let mut images = ImageAtlas::default();
    let cache = rune_image::ImageCache::new(Arc::new(|| {}));

    let side = rune_image::STANDALONE_IMAGE_THRESHOLD + 64;
    let img = cache.rgba(side, side, vec![160u8; side as usize * side as usize * 4]);
    assert_eq!(img.wait(), Ok([side, side]));
    let p0 = images.place(img.pixels(), [side as f32, side as f32]).expect("place mip 0");
    let quarter = (side / 4) as f32;
    let p1 = images.place(img.pixels(), [quarter, quarter]).expect("place lower mip");
    assert_ne!(p0.page, p1.page);
    let mut meta0 = images.pages[p0.page].standalone_meta().expect("standalone mip 0");
    let mut meta1 = images.pages[p1.page].standalone_meta().expect("standalone lower mip");
    let source_id = meta0.source_id;
    super::super::hooks::sync_image_page_vectors(&mut renderer, images.pages.len());

    meta0.gpu_alloc_id = 42;
    meta1.gpu_alloc_id = 42;
    let mut dropped = false;
    assert!(!renderer.upload_standalone_page(&device, &queue, &mut images, p0.page, meta0, None, true, &mut dropped));
    assert!(!renderer.upload_standalone_page(&device, &queue, &mut images, p1.page, meta1, None, true, &mut dropped));
    let budgeted_tex = renderer
        .uploads
        .block_images
        .standalone_textures
        .get(&source_id)
        .map(|st| {
            assert_eq!(st.alloc_id, 42);
            assert_eq!(st.ref_count, 2);
            st.texture.clone_handle()
        })
        .expect("budgeted standalone entry");

    // Simulate disabling the GPU budget (gpu_alloc_id drops from 42 to 0).
    meta0.gpu_alloc_id = 0;
    meta1.gpu_alloc_id = 0;
    dropped = false;
    assert!(!renderer.upload_standalone_page(&device, &queue, &mut images, p0.page, meta0, None, false, &mut dropped));
    assert!(dropped, "alloc_id 42 -> 0 must replace the budgeted entry instead of aliasing it");
    assert!(renderer.images[p1.page].is_none(), "stale alloc_id 42 sibling must be unbound");
    let st = renderer
        .uploads
        .block_images
        .standalone_textures
        .get(&source_id)
        .expect("unbudgeted standalone entry");
    assert_eq!(st.alloc_id, 0);
    assert_eq!(st.ref_count, 1);
    assert!(st.texture.as_ref() != &budgeted_tex);
    assert_eq!(
        renderer.uploads.block_images.keys[p0.page],
        Some((source_id, meta0.mip_level, meta0.generation, 0))
    );
    assert!(!renderer.upload_standalone_page(&device, &queue, &mut images, p1.page, meta1, None, false, &mut dropped));
    assert_eq!(
        renderer.uploads.block_images.standalone_textures.get(&source_id).map(|e| e.ref_count),
        Some(2)
    );

    if device.features().contains(rune_gpu::Features::TEXTURE_COMPRESSION_BC) {
        let blk = cache.blocks(
            [0x42; 32],
            rune_image::Blocks {
                format: rune_image::BlockFormat::Bc7,
                size: [8, 8],
                levels: vec![Arc::from(vec![0u8; 64]), Arc::from(vec![0u8; 16])],
                gamut: rune_image::ColorGamut::Srgb,
                srgb: true,
                premultiplied: true,
            },
        );
        assert_eq!(blk.wait(), Ok([8, 8]));
        let bp0 = images.place(blk.pixels(), [8.0, 8.0]).expect("place block mip 0");
        let bp1 = images.place(blk.pixels(), [4.0, 4.0]).expect("place block mip 1");
        assert_ne!(bp0.page, bp1.page);
        let mut bmeta0 = images.pages[bp0.page].block_meta().expect("block mip 0");
        let mut bmeta1 = images.pages[bp1.page].block_meta().expect("block mip 1");
        let bsid = bmeta0.source_id;
        super::super::hooks::sync_image_page_vectors(&mut renderer, images.pages.len());

        bmeta0.gpu_alloc_id = 42;
        bmeta1.gpu_alloc_id = 42;
        let mut bdropped = false;
        assert!(!renderer.upload_block_page(&device, &queue, &mut images, bp0.page, bmeta0, None, true, &mut bdropped));
        assert!(!renderer.upload_block_page(&device, &queue, &mut images, bp1.page, bmeta1, None, true, &mut bdropped));
        assert_eq!(
            renderer.uploads.block_images.textures.get(&bsid).map(|bt| (bt.alloc_id, bt.ref_count)),
            Some((42, 2))
        );

        bmeta0.gpu_alloc_id = 0;
        bmeta1.gpu_alloc_id = 0;
        bdropped = false;
        assert!(!renderer.upload_block_page(&device, &queue, &mut images, bp0.page, bmeta0, None, false, &mut bdropped));
        assert!(bdropped);
        assert!(renderer.images[bp1.page].is_none());
        assert_eq!(
            renderer.uploads.block_images.textures.get(&bsid).map(|bt| (bt.alloc_id, bt.ref_count)),
            Some((0, 1))
        );
        assert!(!renderer.upload_block_page(&device, &queue, &mut images, bp1.page, bmeta1, None, false, &mut bdropped));
        assert_eq!(
            renderer.uploads.block_images.textures.get(&bsid).map(|bt| bt.ref_count),
            Some(2)
        );
    }

    assert!(renderer.prune_images(&ImageAtlas::default()));
    assert!(renderer.uploads.block_images.standalone_textures.is_empty());
    assert!(renderer.uploads.block_images.textures.is_empty());
    assert_eq!(renderer.image_texture_count(), 0);
    assert_eq!(renderer.image_texture_bytes(), 0);
}

#[test]
fn budgeted_non_grid_matching_astc_multi_mip_pages_keep_all_sibling_textures_alive_and_draw() {
    let Some((device, queue)) =
        test_device_and_queue_with(rune_gpu::Features::TEXTURE_COMPRESSION_ASTC)
    else {
        return;
    };
    let _budget = GpuBudgetGuard::activate(64 << 20);
    let mut renderer = Renderer::new(&device, OFFSCREEN_FORMAT);
    let mut atlas = Atlas::new();
    let mut images = ImageAtlas::default();
    let cache = rune_image::ImageCache::new(Arc::new(|| {}));

    // 137x137 ASTC 4x4 rounds base to 140x140 (35x35 blocks), while mip 1 is 68x68 (17x17 blocks)
    // vs 140/2 = 70 (18x18 blocks), forcing separate single-mip textures for both head levels.
    assert!(!super::super::compressed::all_mip_block_grids_match([137, 137], [140, 140], 2, 4, 4));
    let void_extent: [u8; 16] = [
        0xFC, 0xFD, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x00, 0x00, 0xFF, 0xFF, 0x00, 0x00, 0xFF,
        0xFF,
    ];
    let mip0: Vec<u8> = void_extent.into_iter().cycle().take(35 * 35 * 16).collect();
    let mip1: Vec<u8> = void_extent.into_iter().cycle().take(17 * 17 * 16).collect();
    let img = cache.blocks(
        [0xA5; 32],
        rune_image::Blocks {
            format: rune_image::BlockFormat::Astc { w: 4, h: 4 },
            size: [137, 137],
            levels: vec![Arc::from(mip0), Arc::from(mip1)],
            gamut: rune_image::ColorGamut::Srgb,
            srgb: true,
            premultiplied: true,
        },
    );
    assert_eq!(img.wait(), Ok([137, 137]));

    let p0 = images.place(img.pixels(), [137.0, 137.0]).expect("place astc mip 0");
    let p1 = images.place(img.pixels(), [68.0, 68.0]).expect("place astc mip 1");
    assert_ne!(p0.page, p1.page);
    let m0 = images.pages[p0.page].block_meta().expect("astc mip 0 meta");
    let m1 = images.pages[p1.page].block_meta().expect("astc mip 1 meta");
    assert_eq!((m0.mip_level, m1.mip_level), (0, 1));
    assert_eq!((m0.source_id, m0.generation), (m1.source_id, m1.generation));

    let validation = device.push_error_scope(rune_gpu::ErrorFilter::Validation);
    super::super::hooks::sync_image_page_vectors(&mut renderer, images.pages.len());
    let mut dropped = false;
    assert!(!renderer.upload_block_page(&device, &queue, &mut images, p0.page, m0, None, true, &mut dropped));
    assert!(!renderer.upload_block_page(&device, &queue, &mut images, p1.page, m1, None, true, &mut dropped));
    assert!(renderer.uploads.block_images.textures.is_empty());

    let b0 = crate::residency::texture_logical_bytes(&renderer.images[p0.page].as_ref().unwrap().0);
    let b1 = crate::residency::texture_logical_bytes(&renderer.images[p1.page].as_ref().unwrap().0);
    let group_key = (m0.source_id, m0.generation);
    let group = Arc::clone(
        &renderer
            .uploads
            .block_images
            .owned_head_groups
            .get(&group_key)
            .expect("shared mip group")
            .0,
    );
    assert_eq!(group.mip_count_for_test(), 2);
    assert_eq!(group.total_bytes_for_test(), b0 + b1);
    assert_eq!(images.resident_bytes(), b0 + b1);

    let target = Offscreen::new(&device, 256, 256);
    let instances = [
        Instance {
            rect: [0.0, 0.0, 137.0, 137.0],
            fill: [1.0; 4],
            params: [p0.page as f32, KIND_IMAGE, 0.0, 0.0],
            uv: [0.0, 0.0, 137.0, 137.0],
            clip: NO_CLIP,
            ..Zeroable::zeroed()
        },
        Instance {
            rect: [144.0, 0.0, 68.0, 68.0],
            fill: [1.0; 4],
            params: [p1.page as f32, KIND_IMAGE, 0.0, 0.0],
            uv: [0.0, 0.0, 68.0, 68.0],
            clip: NO_CLIP,
            ..Zeroable::zeroed()
        },
    ];
    renderer.prepare(&device, &queue, &mut atlas, &instances, (256, 256));
    let mut enc = device.create_command_encoder(&Default::default());
    renderer.draw(&mut enc, &target.view, [0.0, 0.0, 0.0, 1.0]);
    renderer.submit(&queue, enc);
    let err = rune_core::task::block_on(validation.pop());
    assert!(err.is_none(), "unexpected GPU validation error drawing sibling ASTC mips: {err:?}");

    assert!(renderer.unbind_image_page(p0.page, &images));
    assert_eq!(group.mip_count_for_test(), 1);
    assert_eq!(group.total_bytes_for_test(), b1);
    assert_eq!(images.resident_bytes(), b1);
    assert_eq!(renderer.uploads.block_images.owned_head_groups.len(), 1);
    assert!(renderer.unbind_image_page(p1.page, &images));
    assert_eq!(images.resident_bytes(), 0);
    assert!(renderer.uploads.block_images.owned_head_groups.is_empty());
    assert_eq!(renderer.image_texture_count(), 0);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn worker_per_mip_block_adoption_sharing_and_disabled_feature_fallback() {
    use crate::upload::worker::{ImageUploadGuard, UploadedImageTexture, take_image_upload_thread_counters};

    let (feat, fmt, block) = if test_device_and_queue_with(rune_gpu::Features::TEXTURE_COMPRESSION_ASTC).is_some() {
        (rune_gpu::Features::TEXTURE_COMPRESSION_ASTC, rune_image::BlockFormat::Astc { w: 4, h: 4 },
            [0xFC, 0xFD, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x00, 0x00, 0xFF, 0xFF, 0x00, 0x00, 0xFF, 0xFF])
    } else {
        (rune_gpu::Features::TEXTURE_COMPRESSION_BC, rune_image::BlockFormat::Bc7,
            [0x40, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00])
    };
    let Some((device, queue)) = test_device_and_queue_with(feat) else { return };
    let make_levels = || vec![
        Arc::from(block.into_iter().cycle().take(128 * 93 * 16).collect::<Vec<u8>>()),
        Arc::from(block.into_iter().cycle().take(64 * 46 * 16).collect::<Vec<u8>>()),
        Arc::from(block.into_iter().cycle().take(32 * 23 * 16).collect::<Vec<u8>>()),
    ];
    let _budget = GpuBudgetGuard::activate(64 << 20);
    let cache = rune_image::ImageCache::new(Arc::new(|| {}));
    {
        let key = crate::DeviceKey::next();
        let dev_key = key.as_u64();
        let (mut r1, mut r2) = (Renderer::new(&device, OFFSCREEN_FORMAT), Renderer::new(&device, OFFSCREEN_FORMAT));
        r1.set_device_key(key);
        r2.set_device_key(key);
        let _guard = ImageUploadGuard::register(&device, &queue, key, Arc::new(AtomicBool::new(false)));
        let img = cache.blocks([0xB1; 32], rune_image::Blocks {
            format: fmt, size: [512, 369], levels: make_levels(),
            gamut: rune_image::ColorGamut::Srgb, srgb: true, premultiplied: true,
        });
        assert_eq!(img.wait(), Ok([512, 369]));
        img.warm();
        let deadline = rune_core::time::now() + std::time::Duration::from_secs(5);
        while !img.is_resident_on(dev_key) {
            assert!(rune_core::time::now() < deadline, "worker did not publish 512x369 per-mip head");
            std::thread::yield_now();
        }
        let mut images = ImageAtlas::default();
        let p0 = images.place(img.pixels(), [512.0, 369.0]).expect("mip 0");
        let p1 = images.place(img.pixels(), [256.0, 184.0]).expect("mip 1");
        let p2 = images.place(img.pixels(), [128.0, 92.0]).expect("mip 2");
        let uploaded = images.page_gpu_handle(p0.page, dev_key).expect("handle")
            .downcast::<UploadedImageTexture>().map_err(|_| "type").expect("UploadedImageTexture");
        assert!(uploaded.is_block_native && uploaded.is_per_mip() && uploaded.base_mip == 0 && uploaded.mip_count == 3);
        let (m0, m1, m2) = (images.pages[p0.page].block_meta().unwrap(), images.pages[p1.page].block_meta().unwrap(), images.pages[p2.page].block_meta().unwrap());
        super::super::hooks::sync_image_page_vectors(&mut r1, images.pages.len());
        super::super::hooks::sync_image_page_vectors(&mut r2, images.pages.len());
        let _reset = take_image_upload_thread_counters();
        let mut dropped = false;
        assert!(!r1.upload_block_page(&device, &queue, &mut images, p0.page, m0, Some(dev_key), true, &mut dropped));
        assert!(!r1.upload_block_page(&device, &queue, &mut images, p1.page, m1, Some(dev_key), true, &mut dropped));
        assert!(!r1.upload_block_page(&device, &queue, &mut images, p2.page, m2, Some(dev_key), true, &mut dropped));
        assert!(!r2.upload_block_page(&device, &queue, &mut images, p0.page, m0, Some(dev_key), true, &mut dropped));
        let c = take_image_upload_thread_counters();
        assert_eq!((c.textures_adopted, c.texture_writes, c.textures_created), (4, 0, 0));
        assert!(r1.images[p0.page].as_ref().unwrap().0.as_ref() == r2.images[p0.page].as_ref().unwrap().0.as_ref());
        let native_bytes = [p0.page, p1.page, p2.page].into_iter()
            .map(|p| crate::residency::texture_logical_bytes(&r1.images[p].as_ref().unwrap().0)).sum::<u64>();
        assert_eq!(images.resident_bytes(), native_bytes);
        assert!(r1.unbind_image_page(p0.page, &images));
        assert_eq!(images.resident_bytes(), native_bytes);
    }
    // Disabled compression feature override forces RGBA8 multi-mip fallback on worker & UI adopts it.
    let key_fb = crate::DeviceKey::next();
    let dev_fb = key_fb.as_u64();
    let mut ren_fb = Renderer::new(&device, OFFSCREEN_FORMAT);
    ren_fb.set_disabled_compression_features(feat);
    ren_fb.set_device_key(key_fb);
    let _guard_fb = ImageUploadGuard::register(&device, &queue, key_fb, Arc::new(AtomicBool::new(false)));
    let img_fb = cache.blocks([0xB2; 32], rune_image::Blocks {
        format: fmt, size: [512, 369], levels: make_levels(),
        gamut: rune_image::ColorGamut::Srgb, srgb: true, premultiplied: true,
    });
    assert_eq!(img_fb.wait(), Ok([512, 369]));
    img_fb.warm();
    let deadline = rune_core::time::now() + std::time::Duration::from_secs(5);
    while !img_fb.is_resident_on(dev_fb) {
        assert!(rune_core::time::now() < deadline, "worker did not publish fallback RGBA8 head");
        std::thread::yield_now();
    }
    let mut images_fb = ImageAtlas::default();
    let p0 = images_fb.place(img_fb.pixels(), [512.0, 369.0]).expect("fb mip 0");
    let up_fb = images_fb.page_gpu_handle(p0.page, dev_fb).expect("fb handle")
        .downcast::<UploadedImageTexture>().map_err(|_| "type").expect("UploadedImageTexture");
    assert!(!up_fb.is_block_native && !up_fb.is_per_mip());
    let m0 = images_fb.pages[p0.page].block_meta().unwrap();
    super::super::hooks::sync_image_page_vectors(&mut ren_fb, images_fb.pages.len());
    let _reset = take_image_upload_thread_counters();
    let mut dropped = false;
    assert!(!ren_fb.upload_block_page(&device, &queue, &mut images_fb, p0.page, m0, Some(dev_fb), true, &mut dropped));
    let c = take_image_upload_thread_counters();
    assert_eq!((c.textures_adopted, c.texture_writes, c.textures_created), (1, 0, 0));
}
