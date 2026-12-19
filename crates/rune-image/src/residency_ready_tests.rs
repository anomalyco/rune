//! Unit tests for zero-I/O `file_scaled`, pre-body KTX2 multi-width deduplication, pre-device
//! `is_ready()` deferral, and off-thread tail publication for synchronous `blocks` / small RGBA
//! under `GpuBudget` (#6559).

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::ThreadId;
use std::time::Duration;

use crate::gpu_upload::test_scope;
use crate::{
    BlockFormat, Blocks, ColorGamut, GpuBudget, GpuImageUploader, GpuUploadPayload, ImageCache,
    PublishedTail, TailPageMeta, register_gpu_uploader, reset_residency_for_test,
    take_fs_ops_on_current_thread, unregister_gpu_uploader,
};

struct ReadyBudgetGuard {
    devices: Vec<u64>,
    _lock: test_scope::ScopeGuard,
}

impl ReadyBudgetGuard {
    fn lock() -> Self {
        let lock = test_scope::enter();
        reset_residency_for_test();
        Self { devices: Vec::new(), _lock: lock }
    }

    fn register<U: GpuImageUploader + 'static>(&mut self, device_key: u64, uploader: &Arc<U>) {
        self.devices.push(device_key);
        register_gpu_uploader(Arc::downgrade(uploader) as std::sync::Weak<dyn GpuImageUploader>);
    }
}

impl Drop for ReadyBudgetGuard {
    fn drop(&mut self) {
        for key in self.devices.drain(..) {
            unregister_gpu_uploader(key);
        }
        reset_residency_for_test();
    }
}

fn wait_until(timeout: Duration, mut pred: impl FnMut() -> bool) -> bool {
    let start = rune_core::time::now();
    while !pred() {
        if start.elapsed() >= timeout {
            return false;
        }
        std::thread::yield_now();
    }
    true
}

fn encode_solid_png(w: u32, h: u32, rgba: [u8; 4]) -> Vec<u8> {
    crate::test_fixtures::encode_png_solid(w, h, rgba)
}

/// Encodes one 16-byte ASTC 2D void-extent block (constant colour across the block).
fn astc_void_extent(rgba: [u8; 4]) -> [u8; 16] {
    let mut blk = [0u8; 16];
    let lo: u64 = 0xFFFF_FFFF_FFFF_FDFC;
    blk[0..8].copy_from_slice(&lo.to_le_bytes());
    let srgb = |c: u8| -> u16 { (u16::from(c) << 8) | 0x80 };
    let alpha = |c: u8| -> u16 { (u16::from(c) << 8) | u16::from(c) };
    blk[8..10].copy_from_slice(&srgb(rgba[0]).to_le_bytes());
    blk[10..12].copy_from_slice(&srgb(rgba[1]).to_le_bytes());
    blk[12..14].copy_from_slice(&srgb(rgba[2]).to_le_bytes());
    blk[14..16].copy_from_slice(&alpha(rgba[3]).to_le_bytes());
    blk
}

/// Builds a valid uncompressed ASTC 4×4 sRGB KTX2 file with `level_count` mip levels (largest
/// `width × height`, smallest-first per KTX2 §3.8).
fn build_astc4x4_ktx2(width: u32, height: u32, level_count: usize, rgba: [u8; 4]) -> Vec<u8> {
    let block = astc_void_extent(rgba);
    let mut levels: Vec<Vec<u8>> = Vec::with_capacity(level_count);
    for lv in 0..level_count {
        let mw = (width >> lv).max(1);
        let mh = (height >> lv).max(1);
        let blocks = (mw.div_ceil(4) * mh.div_ceil(4)) as usize;
        let mut buf = Vec::with_capacity(blocks * 16);
        for _ in 0..blocks {
            buf.extend_from_slice(&block);
        }
        levels.push(buf);
    }

    let mut dfd = Vec::with_capacity(28);
    dfd.extend_from_slice(&28u32.to_le_bytes());
    dfd.extend_from_slice(&0u32.to_le_bytes());
    dfd.extend_from_slice(&((24u32 << 16) | 2u32).to_le_bytes());
    let w2 = (1u32 << 8) | (2u32 << 16) | (1u32 << 24); // sRGB primaries, sRGB transfer, premul
    dfd.extend_from_slice(&w2.to_le_bytes());
    dfd.extend_from_slice(&[0u8; 12]);

    let level_idx_len = level_count * 24;
    let dfd_off = 80 + level_idx_len;
    let mut data_off = (dfd_off + dfd.len()).next_multiple_of(16);

    let mut entries = vec![(0u64, 0u64, 0u64); level_count];
    let mut data_section = Vec::new();
    for lv in (0..level_count).rev() {
        let pad = data_off.next_multiple_of(16) - data_off;
        data_section.resize(data_section.len() + pad, 0);
        data_off += pad;
        let len = levels[lv].len() as u64;
        entries[lv] = (data_off as u64, len, len);
        data_section.extend_from_slice(&levels[lv]);
        data_off += levels[lv].len();
    }

    let mut out = Vec::with_capacity(data_off);
    out.extend_from_slice(&crate::ktx2::KTX2_IDENTIFIER);
    out.extend_from_slice(&158u32.to_le_bytes()); // VK_FORMAT_ASTC_4x4_SRGB_BLOCK
    out.extend_from_slice(&1u32.to_le_bytes()); // typeSize
    out.extend_from_slice(&width.to_le_bytes());
    out.extend_from_slice(&height.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes()); // depth
    out.extend_from_slice(&0u32.to_le_bytes()); // layers
    out.extend_from_slice(&1u32.to_le_bytes()); // faces
    out.extend_from_slice(&(level_count as u32).to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes()); // supercompression = none
    out.extend_from_slice(&(dfd_off as u32).to_le_bytes());
    out.extend_from_slice(&(dfd.len() as u32).to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes()); // kvd_offset
    out.extend_from_slice(&0u32.to_le_bytes()); // kvd_length
    out.extend_from_slice(&0u64.to_le_bytes()); // sgd_offset
    out.extend_from_slice(&0u64.to_le_bytes()); // sgd_length
    assert_eq!(out.len(), 80);
    for (off, len, uncomp) in entries {
        out.extend_from_slice(&off.to_le_bytes());
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(&uncomp.to_le_bytes());
    }
    out.extend_from_slice(&dfd);
    let pad = (dfd_off + dfd.len()).next_multiple_of(16) - (dfd_off + dfd.len());
    out.resize(out.len() + pad, 0);
    out.extend_from_slice(&data_section);
    out
}

fn make_astc_64_blocks(rgba: [u8; 4]) -> Blocks {
    let blk = astc_void_extent(rgba);
    let mut levels = Vec::new();
    for lv in 0..=6u32 {
        let s = (64u32 >> lv).max(1);
        let n = (s.div_ceil(4) * s.div_ceil(4)) as usize;
        let mut buf = Vec::with_capacity(n * 16);
        for _ in 0..n {
            buf.extend_from_slice(&blk);
        }
        levels.push(Arc::from(buf));
    }
    Blocks {
        format: BlockFormat::Astc { w: 4, h: 4 },
        size: [64, 64],
        levels,
        gamut: ColorGamut::Srgb,
        srgb: true,
        premultiplied: true,
    }
}

struct LeaseGuard(Arc<AtomicUsize>);
impl Drop for LeaseGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

struct MockTailUploader {
    device_key: u64,
    alive: Arc<AtomicBool>,
    live_leases: Arc<AtomicUsize>,
    tail_publishes: AtomicUsize,
    publish_threads: Mutex<Vec<ThreadId>>,
    shared_tex: Arc<dyn std::any::Any + Send + Sync>,
}

impl MockTailUploader {
    fn new(device_key: u64) -> Arc<Self> {
        Arc::new(Self {
            device_key,
            alive: Arc::new(AtomicBool::new(true)),
            live_leases: Arc::new(AtomicUsize::new(0)),
            tail_publishes: AtomicUsize::new(0),
            publish_threads: Mutex::new(Vec::new()),
            shared_tex: Arc::new(0xCAFE_BABEu64),
        })
    }
}

impl GpuImageUploader for MockTailUploader {
    fn device_key(&self) -> u64 {
        self.device_key
    }
    fn max_texture_dim(&self) -> u32 {
        8192
    }
    fn is_live(&self) -> bool {
        self.alive.load(Ordering::Acquire)
    }
    fn enqueue(&self, _payload: GpuUploadPayload) -> bool {
        true
    }
    fn publish_tail_sync(&self, payload: &GpuUploadPayload) -> bool {
        let Some((lv, tw, th)) = crate::first_tail_level(payload.size(), payload.mip_count()) else {
            return false;
        };
        self.live_leases.fetch_add(1, Ordering::AcqRel);
        let lease: Arc<dyn std::any::Any + Send + Sync> =
            Arc::new(LeaseGuard(Arc::clone(&self.live_leases)));
        let published = payload.publish_tail(PublishedTail {
            device_key: self.device_key,
            generation: payload.generation,
            level: lv,
            page_id: 1,
            page_size: [256, 256],
            rect: [0, 0, tw, th],
            meta: TailPageMeta::Rgba8,
            gamut: payload.gamut,
            page_texture: Arc::clone(&self.shared_tex),
            lease,
            alive: Arc::downgrade(&self.alive),
        });
        if published {
            self.tail_publishes.fetch_add(1, Ordering::Relaxed);
            self.publish_threads
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(std::thread::current().id());
        }
        published
    }
}

#[test]
fn cold_file_scaled_executes_zero_ui_thread_fs_ops_across_1000_calls() {
    let dir = std::env::temp_dir().join(format!(
        "rune-file-scaled-zero-io-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    std::fs::create_dir_all(&dir).ok();
    let ktx_path = dir.join("sample.ktx2");
    std::fs::write(&ktx_path, build_astc4x4_ktx2(128, 128, 8, [120, 180, 220, 255])).unwrap();

    let cache = ImageCache::new(Arc::new(|| {}));
    let _ = take_fs_ops_on_current_thread();

    let mut handles = Vec::with_capacity(1000);
    for i in 0..1000u32 {
        let path = if i % 4 == 0 {
            ktx_path.clone()
        } else {
            dir.join(format!("missing-{i}.ktx2"))
        };
        let w = 16.0 + (i % 64) as f32;
        handles.push(cache.file_scaled(&path, w, 1.0));
    }

    assert_eq!(
        take_fs_ops_on_current_thread(),
        0,
        "1,000 cold file_scaled calls must execute 0 filesystem syscalls on the UI thread"
    );
    drop(handles);
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn concurrent_cold_ktx2_widths_decode_body_once_and_share_one_tail_slot() {
    let mut guard = ReadyBudgetGuard::lock();
    const DEV_KEY: u64 = 0x6559_0001;
    let uploader = MockTailUploader::new(DEV_KEY);
    guard.register(DEV_KEY, &uploader);
    ImageCache::set_gpu_budget(Some(GpuBudget {
        resident: 16 * 1024 * 1024,
        volatile: 0,
    }));

    let dir = std::env::temp_dir().join(format!(
        "rune-ktx2-prebody-dedup-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    std::fs::create_dir_all(&dir).ok();
    let ktx_path = dir.join("dedup.ktx2");
    // 256×256 KTX2 (9 mip levels): widths 33..=52 all pick start_level = 2 (64×64).
    std::fs::write(&ktx_path, build_astc4x4_ktx2(256, 256, 9, [200, 90, 60, 255])).unwrap();

    let wakes = Arc::new(AtomicUsize::new(0));
    let w = Arc::clone(&wakes);
    let cache = ImageCache::new(Arc::new(move || {
        w.fetch_add(1, Ordering::Relaxed);
    }));

    let body_before = crate::ktx2::ktx2_body_decodes_for_path(&ktx_path);
    let _ = take_fs_ops_on_current_thread();

    let mut imgs: Vec<_> = (33..=52u32)
        .map(|width| cache.file_scaled(&ktx_path, width as f32, 1.0))
        .collect();
    assert_eq!(
        take_fs_ops_on_current_thread(),
        0,
        "cold concurrent file_scaled calls must execute 0 UI-thread fs ops"
    );

    for img in &imgs {
        assert_eq!(img.wait(), Ok([64, 64]));
        assert!(img.is_ready());
    }

    assert_eq!(
        crate::ktx2::ktx2_body_decodes_for_path(&ktx_path) - body_before,
        1,
        "20 concurrent cold widths resolving to the same KTX2 start_level must decode the body ONCE"
    );
    assert_eq!(
        uploader.tail_publishes.load(Ordering::Relaxed),
        1,
        "20 concurrent widths must publish ONE shared tail slot"
    );
    assert_eq!(
        uploader.live_leases.load(Ordering::Acquire),
        1,
        "all 20 handles must share ONE tail slot lease"
    );

    // Dropping 19 of the 20 handles (including the canonical winner) keeps the single shared
    // tail lease AND the canonical `level_id` cache entry alive so another width at the same
    // start_level deduplicates with 0 extra body decodes and 0 extra tail publishes!
    let last = imgs.pop().unwrap();
    drop(imgs);
    assert_eq!(
        uploader.live_leases.load(Ordering::Acquire),
        1,
        "remaining follower handle must keep the shared tail lease alive"
    );
    let extra = cache.file_scaled(&ktx_path, 48.0, 1.0);
    assert_eq!(extra.wait(), Ok([64, 64]));
    assert!(extra.is_ready());
    assert_eq!(crate::ktx2::ktx2_body_decodes_for_path(&ktx_path) - body_before, 1);
    assert_eq!(uploader.tail_publishes.load(Ordering::Relaxed), 1);
    assert_eq!(uploader.live_leases.load(Ordering::Acquire), 1);
    drop(extra);
    drop(last);
    assert_eq!(
        uploader.live_leases.load(Ordering::Acquire),
        0,
        "dropping the final handle must release the shared tail lease"
    );

    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn pre_device_decoded_images_defer_ready_until_uploader_registers_and_wake_once() {
    let mut guard = ReadyBudgetGuard::lock();
    ImageCache::set_gpu_budget(Some(GpuBudget {
        resident: 16 * 1024 * 1024,
        volatile: 0,
    }));

    let wakes = Arc::new(AtomicUsize::new(0));
    let w = Arc::clone(&wakes);
    let cache = ImageCache::new(Arc::new(move || {
        w.fetch_add(1, Ordering::Relaxed);
    }));

    let png = encode_solid_png(128, 128, [40, 160, 220, 255]);
    let img = cache.load(png);
    // Pure-CPU wait() completes without deadlocking when no GPU uploader is registered yet.
    assert_eq!(img.wait(), Ok([128, 128]));
    assert!(
        !img.is_ready(),
        "under an active GPU budget, is_ready() must stay false before any device uploader publishes the tail"
    );
    assert_eq!(
        wakes.load(Ordering::Acquire),
        0,
        "pre-device decode must not fire the cache waker before the tail is drawable"
    );

    // Registering the first live uploader publishes pending tails off-thread, flips ready, wakes ONCE.
    const DEV_KEY: u64 = 0x6559_0002;
    let ui_thread = std::thread::current().id();
    let uploader = MockTailUploader::new(DEV_KEY);
    guard.register(DEV_KEY, &uploader);

    assert!(
        wait_until(Duration::from_secs(5), || img.is_ready()),
        "registering the first live uploader must publish pending tail and flip is_ready()"
    );
    assert!(
        wait_until(Duration::from_secs(2), || wakes.load(Ordering::Acquire) >= 1),
        "cache waker must fire once when tail becomes drawable"
    );
    assert_eq!(uploader.tail_publishes.load(Ordering::Relaxed), 1);
    assert_eq!(wakes.load(Ordering::Acquire), 1);
    let threads = uploader.publish_threads.lock().unwrap().clone();
    assert!(
        threads.iter().all(|&t| t != ui_thread),
        "pre-device tail publication must run off the UI thread"
    );
}

#[test]
fn pre_device_decoded_images_become_ready_when_budget_cleared() {
    let _guard = ReadyBudgetGuard::lock();
    ImageCache::set_gpu_budget(Some(GpuBudget {
        resident: 16 * 1024 * 1024,
        volatile: 0,
    }));

    let wakes = Arc::new(AtomicUsize::new(0));
    let w = Arc::clone(&wakes);
    let cache = ImageCache::new(Arc::new(move || {
        w.fetch_add(1, Ordering::Relaxed);
    }));

    let img = cache.load(encode_solid_png(128, 128, [90, 210, 80, 255]));
    assert_eq!(img.wait(), Ok([128, 128]));
    assert!(!img.is_ready());
    assert_eq!(wakes.load(Ordering::Acquire), 0);

    ImageCache::set_gpu_budget(None);
    assert!(img.is_ready(), "clearing GPU budget must mark pending pre-device images ready");
    assert_eq!(wakes.load(Ordering::Acquire), 1);
}

#[test]
fn sync_blocks_and_inline_rgba_publish_tails_off_thread_under_budget_and_stay_sync_without() {
    let mut guard = ReadyBudgetGuard::lock();
    const DEV_KEY: u64 = 0x6559_0003;
    let ui_thread = std::thread::current().id();
    let uploader = MockTailUploader::new(DEV_KEY);
    guard.register(DEV_KEY, &uploader);

    // 1. Without a GPU budget: both blocks() and inline rgba(32x32) stay immediately synchronous.
    let wakes_sync = Arc::new(AtomicUsize::new(0));
    let ws = Arc::clone(&wakes_sync);
    let cache_sync = ImageCache::new(Arc::new(move || {
        ws.fetch_add(1, Ordering::Relaxed);
    }));
    let blk_sync = cache_sync.blocks([1u8; 32], make_astc_64_blocks([10, 20, 30, 255]));
    assert!(blk_sync.is_ready(), "blocks() without GPU budget must finish synchronously");
    let rgba_sync = cache_sync.rgba(32, 32, [40, 50, 60, 255].repeat(32 * 32));
    assert!(rgba_sync.is_ready(), "inline rgba <= 64x64 without GPU budget must finish synchronously");
    assert_eq!(uploader.tail_publishes.load(Ordering::Relaxed), 0);
    assert_eq!(wakes_sync.load(Ordering::Acquire), 2);

    // 2. Under an active GPU budget: both route tail publish off-thread before is_ready() flips true.
    ImageCache::set_gpu_budget(Some(GpuBudget {
        resident: 16 * 1024 * 1024,
        volatile: 0,
    }));
    let wakes_budget = Arc::new(AtomicUsize::new(0));
    let wb = Arc::clone(&wakes_budget);
    let cache_budget = ImageCache::new(Arc::new(move || {
        wb.fetch_add(1, Ordering::Relaxed);
    }));
    let blk_budget = cache_budget.blocks([2u8; 32], make_astc_64_blocks([200, 100, 50, 255]));
    let rgba_budget = cache_budget.rgba(32, 32, [210, 110, 60, 255].repeat(32 * 32));

    assert_eq!(blk_budget.wait(), Ok([64, 64]));
    assert!(blk_budget.is_ready());
    assert_eq!(rgba_budget.wait(), Ok([32, 32]));
    assert!(rgba_budget.is_ready());
    assert!(wait_until(Duration::from_secs(2), || wakes_budget.load(Ordering::Acquire) == 2));
    assert_eq!(uploader.tail_publishes.load(Ordering::Relaxed), 2);
    let threads = uploader.publish_threads.lock().unwrap().clone();
    assert_eq!(threads.len(), 2);
    assert!(
        threads.iter().all(|&t| t != ui_thread),
        "budgeted sync blocks() and inline rgba() must publish tails off the UI thread"
    );
}

#[test]
fn pre_device_ktx2_followers_wait_without_deadlock_and_wake_once_on_uploader_register() {
    let mut guard = ReadyBudgetGuard::lock();
    ImageCache::set_gpu_budget(Some(GpuBudget {
        resident: 16 * 1024 * 1024,
        volatile: 0,
    }));

    let dir = std::env::temp_dir().join(format!(
        "rune-ktx2-predevice-followers-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    std::fs::create_dir_all(&dir).ok();
    let ktx_path = dir.join("predevice.ktx2");
    std::fs::write(&ktx_path, build_astc4x4_ktx2(256, 256, 9, [80, 200, 120, 255])).unwrap();

    let wakes = Arc::new(AtomicUsize::new(0));
    let w = Arc::clone(&wakes);
    let cache = ImageCache::new(Arc::new(move || {
        w.fetch_add(1, Ordering::Relaxed);
    }));

    let imgs: Vec<_> = (33..=44u32)
        .map(|width| cache.file_scaled(&ktx_path, width as f32, 1.0))
        .collect();
    // Every handle (canonical + all followers) completes pure-CPU wait() without deadlocking,
    // while staying !is_ready() with 0 wakes until a live GPU uploader publishes the tail!
    for img in &imgs {
        assert_eq!(img.wait(), Ok([64, 64]));
        assert!(!img.is_ready());
    }
    assert_eq!(wakes.load(Ordering::Acquire), 0);

    const DEV_KEY: u64 = 0x6559_0004;
    let uploader = MockTailUploader::new(DEV_KEY);
    guard.register(DEV_KEY, &uploader);

    assert!(
        wait_until(Duration::from_secs(5), || imgs.iter().all(|i| i.is_ready())),
        "all pre-device KTX2 handles must become ready once uploader registers"
    );
    assert_eq!(uploader.tail_publishes.load(Ordering::Relaxed), 1);
    assert_eq!(uploader.live_leases.load(Ordering::Acquire), 1);

    drop(imgs);
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn rejecting_uploader_keeps_is_ready_false_until_accepting_uploader_publishes_tail() {
    struct RejectingUploader(u64, Arc<AtomicBool>);
    impl GpuImageUploader for RejectingUploader {
        fn device_key(&self) -> u64 { self.0 }
        fn max_texture_dim(&self) -> u32 { 8192 }
        fn is_live(&self) -> bool { self.1.load(Ordering::Acquire) }
        fn enqueue(&self, _: GpuUploadPayload) -> bool { false }
        fn publish_tail_sync(&self, _: &GpuUploadPayload) -> bool { false }
    }

    let mut guard = ReadyBudgetGuard::lock();
    ImageCache::set_gpu_budget(Some(GpuBudget {
        resident: 16 * 1024 * 1024,
        volatile: 0,
    }));

    const REJECT_KEY: u64 = 0x6559_0005;
    let reject_alive = Arc::new(AtomicBool::new(true));
    let rejector = Arc::new(RejectingUploader(REJECT_KEY, Arc::clone(&reject_alive)));
    guard.register(REJECT_KEY, &rejector);

    let wakes = Arc::new(AtomicUsize::new(0));
    let w = Arc::clone(&wakes);
    let cache = ImageCache::new(Arc::new(move || {
        w.fetch_add(1, Ordering::Relaxed);
    }));

    let img = cache.load(encode_solid_png(128, 128, [220, 70, 90, 255]));
    assert!(
        wait_until(Duration::from_secs(5), || img.size() == Some([128, 128])),
        "CPU decode must finish"
    );
    assert!(
        !img.is_ready(),
        "is_ready() must stay false when every registered uploader rejected tail publication"
    );
    assert_eq!(wakes.load(Ordering::Acquire), 0);

    // Registering a healthy accepting uploader publishes the parked tail and flips ready = true!
    const ACCEPT_KEY: u64 = 0x6559_0006;
    let acceptor = MockTailUploader::new(ACCEPT_KEY);
    guard.register(ACCEPT_KEY, &acceptor);

    assert!(
        wait_until(Duration::from_secs(5), || img.is_ready()),
        "image must become ready once an accepting uploader publishes its tail"
    );
    assert!(wait_until(Duration::from_secs(2), || wakes.load(Ordering::Acquire) == 1));
    assert_eq!(acceptor.tail_publishes.load(Ordering::Relaxed), 1);
}

#[test]
fn dropping_sole_image_in_waker_and_after_wait_frees_tail_leases_immediately() {
    let mut guard = ReadyBudgetGuard::lock();
    const DEV_KEY: u64 = 0x6559_0007;
    let uploader = MockTailUploader::new(DEV_KEY);
    guard.register(DEV_KEY, &uploader);
    ImageCache::set_gpu_budget(Some(GpuBudget {
        resident: 16 * 1024 * 1024,
        volatile: 0,
    }));

    // 1. Dropping the sole handle inside the completion waker must free the tail lease before the
    //    waker returns (the worker has already dropped `PendingPixels` / `Arc<FrameInner>`).
    let slot: Arc<Mutex<Option<crate::Image>>> = Arc::new(Mutex::new(None));
    let stored = Arc::new(AtomicBool::new(false));
    let done = Arc::new(AtomicBool::new(false));
    let leases_before = Arc::new(AtomicUsize::new(usize::MAX));
    let leases_after = Arc::new(AtomicUsize::new(usize::MAX));
    let wakes = Arc::new(AtomicUsize::new(0));

    let slot_w = Arc::clone(&slot);
    let stored_w = Arc::clone(&stored);
    let done_w = Arc::clone(&done);
    let before_w = Arc::clone(&leases_before);
    let after_w = Arc::clone(&leases_after);
    let wakes_w = Arc::clone(&wakes);
    let live_leases_w = Arc::clone(&uploader.live_leases);
    let cache = ImageCache::new(Arc::new(move || {
        wakes_w.fetch_add(1, Ordering::AcqRel);
        if !wait_until(Duration::from_secs(5), || stored_w.load(Ordering::Acquire)) {
            return;
        }
        if let Some(img) = slot_w.lock().unwrap_or_else(|e| e.into_inner()).take() {
            before_w.store(live_leases_w.load(Ordering::Acquire), Ordering::Release);
            drop(img);
            after_w.store(live_leases_w.load(Ordering::Acquire), Ordering::Release);
        }
        done_w.store(true, Ordering::Release);
    }));

    let img = cache.load(encode_solid_png(128, 128, [30, 140, 210, 255]));
    *slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(img);
    stored.store(true, Ordering::Release);

    assert!(
        wait_until(Duration::from_secs(5), || done.load(Ordering::Acquire)),
        "completion waker must run and drop the sole Image handle"
    );
    assert_eq!(wakes.load(Ordering::Acquire), 1);
    assert_eq!(
        leases_before.load(Ordering::Acquire),
        1,
        "PublishedTail lease must be live before dropping the sole Image handle"
    );
    assert_eq!(
        leases_after.load(Ordering::Acquire),
        0,
        "dropping the sole Image inside the completion waker must free PublishedTail leases at once"
    );
    assert_eq!(uploader.live_leases.load(Ordering::Acquire), 0);

    // 2. Dropping the sole handle immediately after `wait()` returns must also free the tail lease
    //    at once without waiting for `PendingReady::complete` to return.
    let wait_cache = ImageCache::new(Arc::new(|| {}));
    let wait_img = wait_cache.load(encode_solid_png(128, 128, [210, 80, 140, 255]));
    assert_eq!(wait_img.wait(), Ok([128, 128]));
    assert!(wait_img.is_ready());
    assert_eq!(uploader.live_leases.load(Ordering::Acquire), 1);
    drop(wait_img);
    assert_eq!(
        uploader.live_leases.load(Ordering::Acquire),
        0,
        "dropping the sole Image immediately after wait() must free PublishedTail leases at once"
    );
}

#[test]
fn finish_frame_and_submit_pin_reuse_atlas_list_capacities_and_clear_on_drop() {
    use crate::pixels::{Backing, ImageAtlas};
    use crate::{
        HeadState, ImageLimits, head_state_for_test, pin_atlas_for_submit, unpin_atlas_after_submit,
    };

    let _guard = ReadyBudgetGuard::lock();
    const DEV_KEY: u64 = 0x7000_9401;
    const HEAD_BYTES: u64 = 192 * 192 * 4;
    ImageCache::set_gpu_budget(Some(GpuBudget { resident: 8 * HEAD_BYTES, volatile: 0 }));

    let cache = ImageCache::new(Arc::new(|| {}));
    let load = |rgba: [u8; 4]| {
        let img = cache.load_with_limits(
            encode_solid_png(192, 192, rgba),
            ImageLimits::new().with_gpu_only(true).with_mips(false),
        );
        assert_eq!(img.wait(), Ok([192, 192]));
        img
    };
    let img_a = load([20, 120, 220, 255]);
    let img_b = load([220, 90, 40, 255]);

    let mut win_a = ImageAtlas::default();
    let mut win_b = ImageAtlas::default();
    for win in [&mut win_a, &mut win_b] {
        win.set_backing(Backing::Gpu);
        win.set_gpu_device_key(Some(DEV_KEY));
    }
    let (id_a, id_b) = (win_a.atlas_id(), win_b.atlas_id());
    assert_eq!(crate::residency::atlas_list_caps_for_test(id_a), None);

    assert!(win_a.place(img_a.pixels(), [192.0, 192.0]).is_some());
    assert!(win_a.place(img_b.pixels(), [192.0, 192.0]).is_some());
    win_a.end_frame();
    let caps = crate::residency::atlas_list_caps_for_test(id_a).expect("tracked atlas lists");
    assert!(caps.0 >= 2 && caps.1 >= 2 && caps.2 >= 2, "unexpected caps: {caps:?}");

    unpin_atlas_after_submit(id_a);
    assert_eq!(crate::residency::atlas_list_caps_for_test(id_a), Some(caps));
    pin_atlas_for_submit(id_a);
    assert_eq!(crate::residency::atlas_list_caps_for_test(id_a), Some(caps));

    // Second frame + shared second window (promotes head sets to `Many`) reuse `win_a`'s buffers.
    assert!(win_a.place(img_a.pixels(), [192.0, 192.0]).is_some());
    assert!(win_a.place(img_b.pixels(), [192.0, 192.0]).is_some());
    assert!(win_b.place(img_a.pixels(), [192.0, 192.0]).is_some());
    win_a.end_frame();
    win_b.end_frame();
    assert_eq!(crate::residency::atlas_list_caps_for_test(id_a), Some(caps));

    unpin_atlas_after_submit(id_a);
    unpin_atlas_after_submit(id_b);
    drop(win_a);
    assert_eq!(crate::residency::atlas_list_caps_for_test(id_a), None);
    drop(win_b);
    assert_eq!(crate::residency::atlas_list_caps_for_test(id_b), None);
    assert_eq!(head_state_for_test(img_a.pixels().id), Some(HeadState::Resident));
}

#[test]
fn two_window_shared_head_keeps_shown_and_pinned_set_buffers_across_redraws() {
    use crate::pixels::{Backing, ImageAtlas};
    use crate::residency::{atlas_list_caps_for_test, device_scope, shown_and_pinned_sets_for_test};
    use crate::{ImageLimits, unpin_atlas_after_submit};

    let _guard = ReadyBudgetGuard::lock();
    const DEV_KEY: u64 = 0x7000_9402;
    const HEAD_BYTES: u64 = 192 * 192 * 4;
    let scope = device_scope(DEV_KEY);
    ImageCache::set_gpu_budget(Some(GpuBudget { resident: 8 * HEAD_BYTES, volatile: 0 }));

    let cache = ImageCache::new(Arc::new(|| {}));
    let load = |rgba: [u8; 4]| {
        let img = cache.load_with_limits(
            encode_solid_png(192, 192, rgba),
            ImageLimits::new().with_gpu_only(true).with_mips(false),
        );
        assert_eq!(img.wait(), Ok([192, 192]));
        img
    };
    let img_a = load([40, 180, 100, 255]);
    let img_b = load([180, 60, 190, 255]);
    let src_a = img_a.pixels().id;

    let mut win_a = ImageAtlas::default();
    let mut win_b = ImageAtlas::default();
    for win in [&mut win_a, &mut win_b] {
        win.set_backing(Backing::Gpu);
        win.set_gpu_device_key(Some(DEV_KEY));
    }
    let (id_a, id_b) = (win_a.atlas_id(), win_b.atlas_id());

    // Both windows display `img_a`, promoting both `shown_last_frame` and `pinned_for_submit` to `Many`.
    assert!(win_a.place(img_a.pixels(), [192.0, 192.0]).is_some());
    assert!(win_b.place(img_a.pixels(), [192.0, 192.0]).is_some());
    win_a.end_frame();
    win_b.end_frame();
    let (shown0, pinned0) = shown_and_pinned_sets_for_test(scope, src_a).expect("tracked head");
    assert_eq!(shown0.1, 2);
    assert_eq!(pinned0.1, 2);

    // Consecutive redraws on `win_a` without an intervening unpin keep both `Many` backing buffers.
    for _ in 0..2 {
        assert!(win_a.place(img_a.pixels(), [192.0, 192.0]).is_some());
        win_a.end_frame();
        assert_eq!(shown_and_pinned_sets_for_test(scope, src_a), Some((shown0, pinned0)));
    }

    // Standard submit-complete unpin releases `win_a`'s pin while keeping `shown_last_frame` intact.
    unpin_atlas_after_submit(id_a);
    let (shown_unpinned, pinned_unpinned) =
        shown_and_pinned_sets_for_test(scope, src_a).expect("tracked head");
    assert_eq!(shown_unpinned, shown0);
    assert_eq!(pinned_unpinned.1, 1);

    // Redrawing `img_a` on `win_a` after unpin still keeps the original `shown_last_frame` buffer.
    assert!(win_a.place(img_a.pixels(), [192.0, 192.0]).is_some());
    win_a.end_frame();
    let (shown_after, pinned_after) =
        shown_and_pinned_sets_for_test(scope, src_a).expect("tracked head");
    assert_eq!(shown_after, shown0);
    assert_eq!(pinned_after.1, 2);

    // Skipping `img_a` on `win_a`'s next frame removes `win_a` from both sets (`2 -> 1`).
    assert!(win_a.place(img_b.pixels(), [192.0, 192.0]).is_some());
    win_a.end_frame();
    let (shown_drop_a, pinned_drop_a) =
        shown_and_pinned_sets_for_test(scope, src_a).expect("tracked head");
    assert_eq!(shown_drop_a.1, 1);
    assert_eq!(pinned_drop_a.1, 1);

    unpin_atlas_after_submit(id_a);
    unpin_atlas_after_submit(id_b);
    let (shown_idle, pinned_idle) =
        shown_and_pinned_sets_for_test(scope, src_a).expect("tracked head");
    assert_eq!(shown_idle.1, 1);
    assert_eq!(pinned_idle.1, 0);

    drop(win_a);
    drop(win_b);
    assert_eq!(atlas_list_caps_for_test(id_a), None);
    assert_eq!(atlas_list_caps_for_test(id_b), None);
    let (shown_none, pinned_none) =
        shown_and_pinned_sets_for_test(scope, src_a).expect("tracked head");
    assert_eq!(shown_none.1, 0);
    assert_eq!(pinned_none.1, 0);
}
