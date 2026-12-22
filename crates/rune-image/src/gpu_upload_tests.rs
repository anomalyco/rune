//! Unit tests for GPU-free off-UI-thread image upload coordination (`Image::warm()`,
//! `Image::is_resident()`, standalone threshold placement, and off-UI-thread sub-mip generation).

use std::ops::Deref;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use crate::gpu_upload::{
    GpuImageUploader, GpuResidentSlot, GpuUploadPayload, STANDALONE_IMAGE_THRESHOLD,
    register_gpu_uploader, unregister_gpu_uploader,
};
use crate::pixels::{Backing, ImageAtlas, Pixels};
use crate::{ImageCache, ImageLimits, take_sub_mip_builds_on_current_thread};



struct MockUploaderGuard {
    uploader: Arc<MockUploader>,
    _lock: crate::gpu_upload::test_scope::ScopeGuard,
}

impl Deref for MockUploaderGuard {
    type Target = MockUploader;

    fn deref(&self) -> &Self::Target {
        &self.uploader
    }
}

impl Drop for MockUploaderGuard {
    fn drop(&mut self) {
        self.uploader.alive.store(false, Ordering::Release);
        unregister_gpu_uploader(self.uploader.device_key);
    }
}

struct MockUploader {
    device_key: u64,
    alive: Arc<AtomicBool>,
    enqueued: Mutex<Vec<GpuUploadPayload>>,
    notify_tx: Mutex<Option<mpsc::Sender<()>>>,
}

impl MockUploader {
    fn register(device_key: u64) -> (MockUploaderGuard, mpsc::Receiver<()>) {
        let lock = crate::gpu_upload::test_scope::enter();
        let (tx, rx) = mpsc::channel();
        let u = Arc::new(Self {
            device_key,
            alive: Arc::new(AtomicBool::new(true)),
            enqueued: Mutex::new(Vec::new()),
            notify_tx: Mutex::new(Some(tx)),
        });
        let weak = Arc::downgrade(&u) as std::sync::Weak<dyn GpuImageUploader>;
        register_gpu_uploader(weak);
        (MockUploaderGuard { uploader: u, _lock: lock }, rx)
    }

    fn take_payloads(&self) -> Vec<GpuUploadPayload> {
        std::mem::take(&mut *self.enqueued.lock().unwrap_or_else(|e| e.into_inner()))
    }
}

impl Drop for MockUploader {
    fn drop(&mut self) {
        self.alive.store(false, Ordering::Release);
        unregister_gpu_uploader(self.device_key);
    }
}

impl GpuImageUploader for MockUploader {
    fn device_key(&self) -> u64 {
        self.device_key
    }

    fn max_texture_dim(&self) -> u32 {
        8192
    }

    fn is_live(&self) -> bool {
        self.alive.load(Ordering::Acquire)
    }

    fn enqueue(&self, payload: GpuUploadPayload) -> bool {
        if !self.is_live() {
            return false;
        }
        self.enqueued
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(payload);
        if let Some(tx) = self
            .notify_tx
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
        {
            tx.send(()).ok();
        }
        true
    }
}

#[test]
fn warm_and_is_resident_lifecycle_pending_resident_evict_and_device_loss() {
    const DEV_KEY: u64 = 0x7000_0001;
    let (uploader, rx) = MockUploader::register(DEV_KEY);
    let wakes = Arc::new(AtomicUsize::new(0));
    let w = Arc::clone(&wakes);
    let cache = ImageCache::new(Arc::new(move || {
        w.fetch_add(1, Ordering::Relaxed);
    }));

    let img = cache.rgba(300, 200, vec![200u8; 300 * 200 * 4]);
    assert_eq!(img.wait(), Ok([300, 200]));
    assert!(!img.is_resident_on(DEV_KEY));

    // Request warm -> payload arrives at mock uploader without blocking UI thread.
    img.warm();
    rx.recv_timeout(Duration::from_secs(2))
        .expect("warm should enqueue payload");
    // Repeat warm() while the upload is already in flight must be deduplicated.
    img.warm();
    assert!(
        !img.is_resident_on(DEV_KEY),
        "must not report resident before worker publishes"
    );

    let payloads = uploader.take_payloads();
    assert_eq!(payloads.len(), 1);
    let wakes_before = wakes.load(Ordering::Relaxed);
    let slot_weak = payloads[0]
        .publish(DEV_KEY, Arc::downgrade(&uploader.alive), Arc::new(42u32))
        .expect("slot alive");
    assert!(img.is_resident_on(DEV_KEY));
    assert!(
        wakes.load(Ordering::Relaxed) > wakes_before,
        "publishing GPU handle must wake cache waker"
    );

    // Explicit eviction clears residency immediately.
    let slot: Arc<GpuResidentSlot> = slot_weak.upgrade().expect("slot still alive");
    slot.evict_device(DEV_KEY);
    assert!(!img.is_resident_on(DEV_KEY));

    // Re-publish, then simulate device loss by flipping `alive = false`.
    let _slot2 = payloads[0].publish(DEV_KEY, Arc::downgrade(&uploader.alive), Arc::new(99u32));
    assert!(img.is_resident_on(DEV_KEY));
    uploader.alive.store(false, Ordering::Release);
    assert!(
        !img.is_resident_on(DEV_KEY),
        "device loss must immediately invalidate residency"
    );
}

#[test]
fn large_decoded_image_builds_sub_mips_off_ui_thread() {
    let cache = ImageCache::new(Arc::new(|| {}));
    // Opaque 1280x720 photo (> STANDALONE_IMAGE_THRESHOLD): sub-mips stay lazy on decode so
    // images drawn >= 0.5x avoid allocating ~33% extra CPU mip bytes while preserving mip_count().
    let rgba = [120u8, 120, 120, 255].repeat(1280 * 720);
    let mip0_bytes = 1280 * 720 * 4;
    let img = cache.rgba(1280, 720, rgba);
    assert_eq!(img.wait(), Ok([1280, 720]));
    let decoded = img.decoded().unwrap().unwrap();
    assert!(
        !decoded.mips.has_sub_mips(),
        "1280x720 opaque decoded image must keep sub-mips lazy until requested"
    );
    assert_eq!(img.decoded_bytes(), mip0_bytes);
    assert_eq!(decoded.mips.len(), crate::mips::mip_count_for(1280, 720));

    let _reset = take_sub_mip_builds_on_current_thread();
    let mut atlas = ImageAtlas::default();
    let placed = atlas
        .place(img.pixels(), [454.0, 256.0])
        .expect("places standalone mip");
    assert_eq!(
        take_sub_mip_builds_on_current_thread(),
        0,
        "placing 1280x720 downscaled at 454x256 must perform 0 UI-thread sub-mip builds"
    );
    assert_eq!(img.decoded_bytes(), mip0_bytes);
    assert_eq!(placed.rect, [0, 0, 640, 360]);
    assert!(atlas.pages[placed.page].standalone_meta().is_some());

    let png = crate::test_fixtures::encode_png_solid(1280, 720, [120, 120, 120, 255]);
    let no_mips = cache.load_with_limits(png, ImageLimits::new().with_mips(false));
    assert_eq!(no_mips.wait(), Ok([1280, 720]));
    assert_eq!(no_mips.mip_count(), 1);
}

#[test]
fn standalone_threshold_routes_large_stills_to_standalone_pages_and_small_to_shelf() {
    assert_eq!(STANDALONE_IMAGE_THRESHOLD, 512);
    let cache = ImageCache::new(Arc::new(|| {}));
    let small = cache.rgba(64, 64, [10, 20, 30, 255].repeat(64 * 64));
    let retina_card = cache.rgba(320, 320, [30, 120, 200, 255].repeat(320 * 320));
    let edge_tile = cache.rgba(512, 256, [60, 160, 90, 255].repeat(512 * 256));
    let large_w = STANDALONE_IMAGE_THRESHOLD + 64;
    let large = cache.rgba(large_w, 128, [220, 40, 60, 255].repeat(large_w as usize * 128));
    assert_eq!(small.wait(), Ok([64, 64]));
    assert_eq!(retina_card.wait(), Ok([320, 320]));
    assert_eq!(edge_tile.wait(), Ok([512, 256]));
    assert_eq!(large.wait(), Ok([large_w, 128]));

    let mut atlas = ImageAtlas::default();
    let p_small = atlas.place(small.pixels(), [64.0, 64.0]).unwrap();
    let p_retina = atlas.place(retina_card.pixels(), [320.0, 320.0]).unwrap();
    let p_edge = atlas.place(edge_tile.pixels(), [512.0, 256.0]).unwrap();
    let p_large = atlas.place(large.pixels(), [large_w as f32, 128.0]).unwrap();
    assert!(
        atlas.pages[p_small.page].standalone_meta().is_none(),
        "small <=512 image stays on shared shelf page"
    );
    assert!(
        atlas.pages[p_retina.page].standalone_meta().is_none(),
        "Retina 320x320 card packs into shared shelf page"
    );
    assert!(
        atlas.pages[p_edge.page].standalone_meta().is_none(),
        "512x256 tile at STANDALONE_IMAGE_THRESHOLD packs into shared shelf page"
    );
    assert_eq!(
        p_small.page, p_retina.page,
        "Retina 320x320 card batches on the same shared shelf page"
    );
    assert!(
        atlas.pages[p_large.page].standalone_meta().is_some(),
        "large >512 image gets dedicated standalone page"
    );
    assert_eq!(p_large.rect, [0, 0, large_w, 128]);
    assert_ne!(p_small.page, p_large.page);

    // CpuPainter readback (`read_page_rgba`) returns exact standalone mip bytes.
    let read = atlas.read_page_rgba(p_large.page);
    assert_eq!(read.len(), large_w as usize * 128 * 4);
    assert_eq!(&read[0..4], &[220, 40, 60, 255]);
}

#[test]
fn gpu_backed_atlas_defers_non_resident_standalone_image_until_worker_publishes() {
    const DEV_KEY: u64 = 0x7000_0002;
    let (uploader, rx) = MockUploader::register(DEV_KEY);
    let cache = ImageCache::new(Arc::new(|| {}));
    let w = STANDALONE_IMAGE_THRESHOLD + 88;
    let h = 200;
    let png = crate::test_fixtures::encode_png_solid(w, h, [50, 180, 90, 255]);
    let img = cache.load_with_limits(png, ImageLimits::new().with_gpu_only(true));
    assert_eq!(img.wait(), Ok([w, h]));
    assert!(img.decoded_bytes() > 0);

    let mut atlas = ImageAtlas::default();
    atlas.set_backing(Backing::Gpu);
    atlas.set_gpu_device_key(Some(DEV_KEY));

    // Before worker finishes, place() queues upload and returns None (never stalls UI thread).
    assert!(atlas.place(img.pixels(), [w as f32, h as f32]).is_none());
    rx.recv_timeout(Duration::from_secs(2))
        .expect("place() must enqueue off-thread GPU upload");
    // Repeat place() while the upload is already in flight must not enqueue a duplicate job.
    assert!(atlas.place(img.pixels(), [w as f32, h as f32]).is_none());

    let payloads = uploader.take_payloads();
    assert_eq!(payloads.len(), 1);
    let (gpu_only_sid, gpu_only_gen) = (payloads[0].source_id, payloads[0].generation);
    assert!(crate::place::is_gpu_only_payload(gpu_only_sid, gpu_only_gen));
    let _slot = payloads[0].publish(DEV_KEY, Arc::downgrade(&uploader.alive), Arc::new(7u32));
    drop(payloads);
    assert!(!crate::place::is_gpu_only_payload(gpu_only_sid, gpu_only_gen));
    assert!(img.is_resident_on(DEV_KEY));
    assert_eq!(
        img.decoded_bytes(),
        0,
        "with_gpu_only(true) releases CPU pixels as soon as off-thread upload publishes"
    );

    // Next frame places immediately as a pre-uploaded standalone page.
    let placed = atlas
        .place(img.pixels(), [w as f32, h as f32])
        .expect("resident standalone image places immediately");
    assert_eq!(placed.rect, [0, 0, w, h]);
    assert!(atlas.page_gpu_handle(placed.page, DEV_KEY).is_some());
}

#[test]
fn rgba_into_without_image_state_falls_back_to_sync_placement() {
    const DEV_KEY: u64 = 0x7000_0003;
    let (_uploader, _rx) = MockUploader::register(DEV_KEY);
    let (wake_tx, wake_rx) = mpsc::channel();
    let cache = ImageCache::new(Arc::new(move || {
        wake_tx.send(()).ok();
    }));

    let w = STANDALONE_IMAGE_THRESHOLD + 88;
    let h = 200;
    let target = Pixels::new();
    cache.rgba_into(
        &target,
        w,
        h,
        [140, 80, 210, 255].repeat(w as usize * h as usize),
    );
    while target.size() != (w, h) {
        wake_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("rgba_into must finish decoding");
    }

    let mut atlas = ImageAtlas::default();
    atlas.set_backing(Backing::Gpu);
    atlas.set_gpu_device_key(Some(DEV_KEY));

    // Off-thread enqueue returns false (no owning Image state), so place() must fall back cleanly
    // to synchronous standalone placement instead of returning None and drawing blank.
    let placed = atlas
        .place(&target, [w as f32, h as f32])
        .expect("rgba_into standalone pixels must fall back to sync placement");
    assert_eq!(placed.rect, [0, 0, w, h]);
    assert!(atlas.pages[placed.page].standalone_meta().is_some());
    assert!(atlas.take_standalone_upload(placed.page).is_some());
}

#[test]
fn second_warm_on_resident_gpu_only_image_does_not_reload_cpu_pixels() {
    const DEV_KEY: u64 = 0x7000_0004;
    let (uploader, rx) = MockUploader::register(DEV_KEY);
    let (wake_tx, wake_rx) = mpsc::channel();
    let cache = ImageCache::new(Arc::new(move || {
        wake_tx.send(()).ok();
    }));
    let png = crate::test_fixtures::encode_png_solid(300, 200, [70, 140, 210, 255]);
    let img = cache.load_with_limits(png, ImageLimits::new().with_gpu_only(true));
    assert_eq!(img.wait(), Ok([300, 200]));
    wake_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("initial decode wake");

    img.warm();
    rx.recv_timeout(Duration::from_secs(2))
        .expect("first warm enqueues payload");
    let payloads = uploader.take_payloads();
    assert_eq!(payloads.len(), 1);
    let _slot = payloads[0].publish(DEV_KEY, Arc::downgrade(&uploader.alive), Arc::new(11u32));
    assert!(img.is_resident_on(DEV_KEY));
    assert_eq!(img.decoded_bytes(), 0);
    wake_rx.try_recv().expect("publish fires wake");

    // Second warm() on an already-resident gpu_only image must be a zero-reload no-op.
    img.warm();
    assert!(uploader.take_payloads().is_empty());
    assert_eq!(
        img.decoded_bytes(),
        0,
        "second warm() must never reload discarded gpu_only CPU pixels"
    );
    assert!(
        wake_rx.try_recv().is_err(),
        "second warm() on resident image must not trigger reload wakes"
    );
}

#[test]
fn dead_device_publish_preserves_gpu_only_cpu_pixels() {
    const DEV_KEY: u64 = 0x7000_0005;
    let (uploader, rx) = MockUploader::register(DEV_KEY);
    let (wake_tx, wake_rx) = mpsc::channel();
    let cache = ImageCache::new(Arc::new(move || {
        wake_tx.send(()).ok();
    }));
    let png = crate::test_fixtures::encode_png_solid(300, 200, [110, 90, 200, 255]);
    let img = cache.load_with_limits(png, ImageLimits::new().with_gpu_only(true));
    assert_eq!(img.wait(), Ok([300, 200]));
    wake_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("initial decode wake");

    img.warm();
    rx.recv_timeout(Duration::from_secs(2))
        .expect("warm enqueues payload");
    let payloads = uploader.take_payloads();
    assert_eq!(payloads.len(), 1);
    uploader.alive.store(false, Ordering::Release);
    assert!(
        payloads[0]
            .publish(DEV_KEY, Arc::downgrade(&uploader.alive), Arc::new(13u32))
            .is_none(),
        "publish on dead device must return None"
    );
    assert!(!img.is_resident_on(DEV_KEY));
    assert!(
        img.decoded_bytes() > 0,
        "dead-device publish must not discard gpu_only CPU pixels"
    );
    assert!(
        wake_rx.try_recv().is_err(),
        "dead-device publish must not fire a bogus wake"
    );
}

#[test]
fn device_key_zero_and_u64_max_report_residency_handle_and_pending_reload() {
    for dev_key in [0u64, u64::MAX] {
        let (uploader, rx) = MockUploader::register(dev_key);
        let (wake_tx, wake_rx) = mpsc::channel();
        let cache = ImageCache::new(Arc::new(move || {
            wake_tx.send(()).ok();
        }));
        let png = crate::test_fixtures::encode_png_solid(300, 200, [180, 70, 220, 255]);
        let img = cache.load_with_limits(png, ImageLimits::new().with_gpu_only(true));
        assert_eq!(img.wait(), Ok([300, 200]));
        wake_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("initial decode wake");

        img.warm();
        rx.recv_timeout(Duration::from_secs(2))
            .expect("warm enqueues payload for sentinel device_key");
        let payloads = uploader.take_payloads();
        assert_eq!(payloads.len(), 1);
        let slot_weak = payloads[0]
            .publish(dev_key, Arc::downgrade(&uploader.alive), Arc::new(dev_key))
            .expect("publish on sentinel device_key must succeed");
        assert!(img.is_resident(), "device_key {dev_key}: is_resident must be true");
        assert!(
            img.is_resident_on(dev_key),
            "device_key {dev_key}: is_resident_on must be true"
        );
        assert_eq!(img.decoded_bytes(), 0);
        wake_rx.try_recv().expect("publish fires wake");

        let mut atlas = ImageAtlas::default();
        atlas.set_backing(Backing::Gpu);
        atlas.set_gpu_device_key(Some(dev_key));
        let placed = atlas
            .place(img.pixels(), [64.0, 64.0])
            .expect("warmed gpu_only image must place on sentinel device_key");
        assert!(
            atlas.page_gpu_handle(placed.page, dev_key).is_some(),
            "device_key {dev_key}: page_gpu_handle must return published handle"
        );

        let slot = slot_weak.upgrade().expect("slot alive");
        slot.note_pending_reload(Some(dev_key));
        assert_eq!(
            slot.take_pending_reload_device(),
            Some(Some(dev_key)),
            "device_key {dev_key}: pending reload target must round-trip without sentinel collision"
        );
        assert_eq!(slot.take_pending_reload_device(), None);
        slot.note_pending_reload(None);
        assert_eq!(slot.take_pending_reload_device(), Some(None));
    }
}

#[test]
fn gpu_only_payload_registry_tracks_refcount_and_clears_on_final_release() {
    let key = (0xBEEF_0001u64, 7u64);
    assert!(!crate::place::is_gpu_only_payload(key.0, key.1));
    crate::place::retain_gpu_only_payload(key.0, key.1);
    crate::place::retain_gpu_only_payload(key.0, key.1);
    assert!(crate::place::is_gpu_only_payload(key.0, key.1));
    crate::place::release_gpu_only_payload(key.0, key.1);
    assert!(crate::place::is_gpu_only_payload(key.0, key.1));
    crate::place::release_gpu_only_payload(key.0, key.1);
    assert!(!crate::place::is_gpu_only_payload(key.0, key.1));
    // Extra release on an absent entry is a safe no-op.
    crate::place::release_gpu_only_payload(key.0, key.1);
    assert!(!crate::place::is_gpu_only_payload(key.0, key.1));
}
