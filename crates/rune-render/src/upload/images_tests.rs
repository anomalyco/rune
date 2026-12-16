use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use bytemuck::Zeroable;
use rune_text::Atlas;

use crate::draw::compact_glyph::{
    CompactGlyphBuilding, CompactGlyphPlan, CompactGlyphState, CompactLifecycleEvent,
};
use crate::{ImageAtlas, Instance, KIND_EFFECT, KIND_RECT, NO_CLIP, OFFSCREEN_FORMAT, Renderer};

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
