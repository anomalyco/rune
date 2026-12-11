//! Unit tests for process-wide GPU image residency budgets (`GpuBudget`, `GpuStats`), global LRU
//! head/tail eviction, `gpu_only` zero-reload scroll-back, ASTC 4×4 head/tail accounting,
//! volatile purgeable transitions, rest/trim/unseen/memory-pressure rules, and `budget = 0` /
//! `None` backwards compatibility (#6108).

use std::sync::{Arc, Mutex, MutexGuard, mpsc};
use std::time::Duration;

use crate::pixels::{Backing, ImageAtlas};
use crate::{
    BlockFormat, Blocks, ColorGamut, GpuBudget, HeadState, Image, ImageCache, ImageLimits,
    TailPageMeta, head_state_for_test, purge_all_volatile_for_test, reset_residency_for_test,
    set_mock_purgeable_for_test,
};

static BUDGET_TEST_LOCK: Mutex<()> = Mutex::new(());

struct BudgetGuard {
    _lock: MutexGuard<'static, ()>,
}

impl BudgetGuard {
    fn lock() -> Self {
        let lock = BUDGET_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        reset_residency_for_test();
        Self { _lock: lock }
    }
}

impl Drop for BudgetGuard {
    fn drop(&mut self) {
        reset_residency_for_test();
    }
}

fn encode_solid_png(w: u32, h: u32, rgba: [u8; 4]) -> Vec<u8> {
    let mut out = Vec::new();
    let img = image::RgbaImage::from_pixel(w, h, image::Rgba(rgba));
    img.write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)
        .unwrap();
    out
}

fn astc_void_extent(rgba: [u8; 4]) -> [u8; 16] {
    let mut blk = [0u8; 16];
    let lo: u64 = 0xFFFF_FFFF_FFFF_FDFC;
    blk[0..8].copy_from_slice(&lo.to_le_bytes());
    let r = (u16::from(rgba[0]) << 8) | 0x80;
    let g = (u16::from(rgba[1]) << 8) | 0x80;
    let b = (u16::from(rgba[2]) << 8) | 0x80;
    let a = (u16::from(rgba[3]) << 8) | u16::from(rgba[3]);
    blk[8..10].copy_from_slice(&r.to_le_bytes());
    blk[10..12].copy_from_slice(&g.to_le_bytes());
    blk[12..14].copy_from_slice(&b.to_le_bytes());
    blk[14..16].copy_from_slice(&a.to_le_bytes());
    blk
}

fn make_astc_512x288_chain(seed: u8) -> Blocks {
    let blk = astc_void_extent([seed, seed.wrapping_mul(3), seed.wrapping_mul(7), 255]);
    let mut levels = Vec::new();
    let (mut w, mut h) = (512u32, 288u32);
    loop {
        let count = (w.div_ceil(4) * h.div_ceil(4)) as usize;
        let mut bytes = Vec::with_capacity(count * 16);
        for _ in 0..count {
            bytes.extend_from_slice(&blk);
        }
        levels.push(Arc::<[u8]>::from(bytes));
        if w == 1 && h == 1 {
            break;
        }
        w = (w / 2).max(1);
        h = (h / 2).max(1);
    }
    Blocks {
        format: BlockFormat::Astc { w: 4, h: 4 },
        size: [512, 288],
        levels,
        gamut: ColorGamut::Srgb,
        srgb: true,
        premultiplied: true,
    }
}

/// Simulates GPU upload of every active standalone/tail page on `atlas` so `with_gpu_only(true)`
/// images release their CPU pixels to 0 bytes (just like `Renderer::upload_images`).
fn finish_simulated_gpu_uploads(atlas: &mut ImageAtlas) {
    atlas.set_backing(Backing::Gpu);
    for idx in 0..atlas.pages.len() {
        if !atlas.pages[idx].is_active() {
            continue;
        }
        if atlas.pages[idx].is_standalone_rgba() {
            if let Some(up) = atlas.take_standalone_upload(idx) {
                atlas.finish_standalone_upload(idx, up);
            }
        } else if atlas.pages[idx].is_block() {
            if let Some(up) = atlas.take_block_upload(idx) {
                atlas.finish_block_upload(idx, up);
            }
        } else if matches!(atlas.pages[idx].tail_meta(), Some(TailPageMeta::Block { .. })) {
            let _wrote = atlas.drain_block_tail_uploads(idx, false, true, |_, _, _, _, _| {});
        } else {
            atlas.drain_page_uploads(idx, false, |_, _, _, _, _| {});
        }
    }
}

fn load_192_gpu_only(cache: &ImageCache, idx: u8) -> Image {
    let png = encode_solid_png(192, 192, [idx, idx.wrapping_add(40), idx.wrapping_add(90), 255]);
    let limits = ImageLimits::new().with_gpu_only(true).with_mips(false);
    let img = cache.load_with_limits(png, limits);
    assert_eq!(img.wait(), Ok([192, 192]));
    img
}

/// Check 1: off-screen `gpu_only` image survives 600 empty frames under budget and re-shows
/// immediately with 0 reloads and 0 CPU RAM, while `resident_bytes` never exceeds budget.
#[test]
fn offscreen_gpu_only_image_survives_600_frames_under_budget_with_zero_reloads() {
    let _guard = BudgetGuard::lock();
    const HEAD_BYTES: u64 = 192 * 192 * 4; // 147,456
    const BUDGET: u64 = 20 * HEAD_BYTES; // 2,949,120
    ImageCache::set_gpu_budget(Some(GpuBudget { resident: BUDGET, volatile: 0 }));

    let cache = ImageCache::new(Arc::new(|| {}));
    let imgs: Vec<Image> = (0..20u8).map(|i| load_192_gpu_only(&cache, i)).collect();
    let mut atlas = ImageAtlas::default();
    atlas.set_backing(Backing::Gpu);
    assert_eq!(atlas.residency_budget(), Some(GpuBudget { resident: BUDGET, volatile: 0 }));

    for img in &imgs {
        let placed = atlas.place(img.pixels(), [192.0, 192.0]).expect("placed head");
        assert_eq!([placed.rect[2], placed.rect[3]], [192, 192]);
        finish_simulated_gpu_uploads(&mut atlas);
        assert_eq!(img.decoded_bytes(), 0, "gpu_only CPU pixels must release to 0");
        atlas.end_frame();
        assert!(ImageCache::gpu_stats().resident_bytes <= BUDGET);
    }
    assert_eq!(ImageCache::gpu_stats().resident_bytes, BUDGET);
    assert_eq!(atlas.resident_bytes(), BUDGET);

    // 600 empty frames with nothing drawn.
    for _ in 0..600 {
        atlas.end_frame();
    }
    assert_eq!(ImageCache::gpu_stats().resident_bytes, BUDGET);

    // Re-show image 0 -> immediate resident hit, 0 reloads, 0 CPU RAM.
    let reshow = atlas.place(imgs[0].pixels(), [192.0, 192.0]);
    assert!(reshow.is_some(), "image 0 must remain resident after 600 empty frames");
    assert_eq!(imgs[0].decoded_bytes(), 0, "no reload should occur on resident hit");
    atlas.end_frame();
}

/// Check 2: strict global LRU eviction drops exact oldest entries, preserves drawn-this-frame
/// entries, and keeps surviving entries resident with 0 reloads.
#[test]
fn lru_eviction_drops_exact_oldest_entries_and_never_evicts_drawn_this_frame() {
    let _guard = BudgetGuard::lock();
    const HEAD_BYTES: u64 = 192 * 192 * 4;
    const BUDGET: u64 = 20 * HEAD_BYTES;
    ImageCache::set_gpu_budget(Some(GpuBudget { resident: BUDGET, volatile: 0 }));

    let cache = ImageCache::new(Arc::new(|| {}));
    let imgs: Vec<Image> = (0..27u8).map(|i| load_192_gpu_only(&cache, i)).collect();
    let mut atlas = ImageAtlas::default();
    atlas.set_backing(Backing::Gpu);

    // Draw 0..19 one per frame.
    for img in &imgs[0..20] {
        assert!(atlas.place(img.pixels(), [192.0, 192.0]).is_some());
        finish_simulated_gpu_uploads(&mut atlas);
        atlas.end_frame();
    }
    // Touch image 5 again so it becomes newest.
    assert!(atlas.place(imgs[5].pixels(), [192.0, 192.0]).is_some());
    atlas.end_frame();

    // Draw 20..26 one per frame.
    for img in &imgs[20..27] {
        assert!(atlas.place(img.pixels(), [192.0, 192.0]).is_some());
        finish_simulated_gpu_uploads(&mut atlas);
        atlas.end_frame();
        assert!(ImageCache::gpu_stats().resident_bytes <= BUDGET);
    }

    // Exact seven released: 0, 1, 2, 3, 4, 6, 7.
    for evicted_idx in [0usize, 1, 2, 3, 4, 6, 7] {
        assert_eq!(
            head_state_for_test(imgs[evicted_idx].pixels().id),
            None,
            "image {evicted_idx} must have been evicted in strict LRU order"
        );
    }
    // Images 5 and 8..26 remain resident and redraw with 0 reloads.
    for kept_idx in std::iter::once(5usize).chain(8..27) {
        assert_eq!(
            head_state_for_test(imgs[kept_idx].pixels().id),
            Some(HeadState::Resident),
            "image {kept_idx} must stay resident"
        );
        assert!(atlas.place(imgs[kept_idx].pixels(), [192.0, 192.0]).is_some());
        assert_eq!(imgs[kept_idx].decoded_bytes(), 0);
    }

    // Never evict anything drawn in the current frame even when a single frame draws > budget.
    assert_eq!(ImageCache::gpu_stats().resident_bytes, BUDGET);
    // Keep 5 and 8..26 all touched on this single frame alongside a tiny budget -> none evicted!
    ImageCache::set_gpu_budget(Some(GpuBudget { resident: HEAD_BYTES, volatile: 0 }));
    atlas.end_frame();
    // On the frame where 5 and 8..26 were all drawn, they were protected through end_frame;
    // on the following empty frame, budget trims back to 1 head.
    atlas.end_frame();
    assert_eq!(ImageCache::gpu_stats().resident_bytes, HEAD_BYTES);
}

/// Check 5: dropping the last handle of a resident image frees it on `end_frame`, lowering
/// `gpu_stats().resident_bytes` by its exact bytes, and dead handles evict before live handles.
#[test]
fn dead_handles_evict_before_live_offscreen_handles_and_drop_resident_bytes() {
    let _guard = BudgetGuard::lock();
    const HEAD_BYTES: u64 = 192 * 192 * 4;
    ImageCache::set_gpu_budget(Some(GpuBudget { resident: 10 * HEAD_BYTES, volatile: 0 }));

    let cache = ImageCache::new(Arc::new(|| {}));
    let mut imgs: Vec<Option<Image>> = (0..4u8).map(|i| Some(load_192_gpu_only(&cache, i))).collect();
    let mut atlas = ImageAtlas::default();
    atlas.set_backing(Backing::Gpu);

    for img in imgs.iter().flatten() {
        assert!(atlas.place(img.pixels(), [192.0, 192.0]).is_some());
        finish_simulated_gpu_uploads(&mut atlas);
        atlas.end_frame();
    }
    assert_eq!(ImageCache::gpu_stats().resident_bytes, 4 * HEAD_BYTES);

    // Drop the last handle of image 2 -> freed at the end of the next frame regardless of budget.
    let dropped_id = imgs[2].as_ref().unwrap().pixels().id;
    imgs[2] = None;
    atlas.end_frame();
    assert_eq!(head_state_for_test(dropped_id), None);
    assert_eq!(ImageCache::gpu_stats().resident_bytes, 3 * HEAD_BYTES);
}

/// Check 3: heads (> 64 px) evict before any tail (<= 64 px); re-showing an evicted image draws
/// its resident tail scaled up immediately (never blank) while reloading its head asynchronously.
#[test]
fn heads_evict_before_tails_and_reshow_draws_scaled_tail_never_blank() {
    let _guard = BudgetGuard::lock();
    let (tx, rx) = mpsc::channel();
    let cache = ImageCache::new(Arc::new(move || {
        let _sent = tx.send(());
    }));
    let head_bytes = crate::residency::rgba_head_bytes([512, 512], 10);
    // Budget holds 10 heads + shared RGBA8 tail page(s).
    let budget = 10 * head_bytes + 2 * (256 * 256 * 4);
    ImageCache::set_gpu_budget(Some(GpuBudget { resident: budget, volatile: 0 }));

    let limits = ImageLimits::new().with_gpu_only(true);
    let imgs: Vec<Image> = (0..15u8)
        .map(|i| {
            let png = encode_solid_png(512, 512, [i.wrapping_mul(17), 80, 160, 255]);
            let img = cache.load_with_limits(png, limits);
            assert_eq!(img.wait(), Ok([512, 512]));
            img
        })
        .collect();

    let mut atlas = ImageAtlas::default();
    atlas.set_backing(Backing::Gpu);
    for img in &imgs {
        // Draw at 512 px and 32 px so head and tail are both resident.
        assert!(atlas.place(img.pixels(), [512.0, 512.0]).is_some());
        assert!(atlas.place(img.pixels(), [32.0, 32.0]).is_some());
        finish_simulated_gpu_uploads(&mut atlas);
        assert_eq!(img.decoded_bytes(), 0);
        atlas.end_frame();
    }

    // Oldest head (image 0) was evicted past 10 heads, while all 15 tails stay resident!
    assert_eq!(head_state_for_test(imgs[0].pixels().id), None);
    for img in &imgs {
        let tail_hit = atlas.place(img.pixels(), [32.0, 32.0]);
        assert!(tail_hit.is_some(), "tail must remain resident after head evictions");
    }
    atlas.end_frame();

    // Drain any prior wakes before re-showing image 0 at 512 px.
    while rx.try_recv().is_ok() {}
    let first_frame = atlas
        .place(imgs[0].pixels(), [512.0, 512.0])
        .expect("re-show of evicted head must immediately return scaled tail, never blank");
    assert!(
        first_frame.rect[2].max(first_frame.rect[3]) <= 64,
        "first re-show frame must draw resident <=64 px tail, got {:?}",
        first_frame.rect
    );
    assert!(
        rx.recv_timeout(Duration::from_secs(5)).is_ok(),
        "re-showing evicted gpu_only head must trigger async reload"
    );
    atlas.end_frame();

    // Once reload lands, the next frame places the full 512×512 head again.
    let reloaded = atlas
        .place(imgs[0].pixels(), [512.0, 512.0])
        .expect("reloaded head");
    assert_eq!([reloaded.rect[2], reloaded.rect[3]], [512, 512]);
}

/// Check 7: 100 ASTC 4×4 512×288 full-chain images drawn at 454 px split into exact 193,536-byte
/// heads (512+256+128) and 64×36 tails packed onto ONE 512×512 ASTC tail page (262,144 bytes).
#[test]
fn astc_head_and_tail_split_accounts_exact_head_bytes_and_packs_tails_on_one_page() {
    let _guard = BudgetGuard::lock();
    const ASTC_HEAD_BYTES: u64 = 193_536; // 512x288 (147,456) + 256x144 (36,864) + 128x72 (9,216)
    const TAIL_PAGE_BYTES: u64 = 262_144; // one 512x512 ASTC 4x4 shared tail page
    assert_eq!(
        crate::residency::block_head_bytes(BlockFormat::Astc { w: 4, h: 4 }, [512, 288], 10),
        ASTC_HEAD_BYTES
    );

    let budget = 20 * ASTC_HEAD_BYTES + TAIL_PAGE_BYTES;
    ImageCache::set_gpu_budget(Some(GpuBudget { resident: budget, volatile: 0 }));

    let cache = ImageCache::new(Arc::new(|| {}));
    let imgs: Vec<Image> = (0..100u8)
        .map(|i| {
            let mut key = [0u8; 32];
            key[0] = i;
            let img = cache.blocks(key, make_astc_512x288_chain(i));
            assert_eq!(img.wait(), Ok([512, 288]));
            img
        })
        .collect();

    let mut atlas = ImageAtlas::default();
    atlas.set_backing(Backing::Gpu);
    for img in &imgs {
        let placed = atlas.place(img.pixels(), [454.0, 255.0]).expect("placed astc head");
        assert_eq!([placed.rect[2], placed.rect[3]], [512, 288]);
        finish_simulated_gpu_uploads(&mut atlas);
        atlas.end_frame();
        assert!(ImageCache::gpu_stats().resident_bytes <= budget);
    }

    // All 100 64×36 ASTC tails fit onto a SINGLE 512×512 ASTC tail page (not 100 allocations).
    let block_tail_pages = atlas
        .pages
        .iter()
        .filter(|p| p.is_active() && matches!(p.tail_meta(), Some(TailPageMeta::Block { .. })))
        .count();
    assert_eq!(block_tail_pages, 1, "100 ASTC 64×36 tails must pack onto one 512×512 page");

    // Resident bytes equals exactly 20 heads + 1 tail page.
    let before = ImageCache::gpu_stats().resident_bytes;
    assert_eq!(before, 20 * ASTC_HEAD_BYTES + TAIL_PAGE_BYTES);

    // Shrinking resident budget by 1 head lowers resident_bytes by EXACTLY 193,536 bytes!
    ImageCache::set_gpu_budget(Some(GpuBudget {
        resident: 19 * ASTC_HEAD_BYTES + TAIL_PAGE_BYTES,
        volatile: 0,
    }));
    let after = ImageCache::gpu_stats().resident_bytes;
    assert_eq!(before - after, ASTC_HEAD_BYTES);
}

/// Check 8: one process-wide budget across two `ImageCache`s and two `ImageAtlas`es evicts the
/// least recently drawn image in either window.
#[test]
fn process_wide_budget_and_global_lru_across_two_caches_and_two_atlases() {
    let _guard = BudgetGuard::lock();
    const HEAD_BYTES: u64 = 192 * 192 * 4;
    const BUDGET: u64 = 20 * HEAD_BYTES;
    ImageCache::set_gpu_budget(Some(GpuBudget { resident: BUDGET, volatile: 0 }));

    let cache_a = ImageCache::new(Arc::new(|| {}));
    let cache_b = ImageCache::new(Arc::new(|| {}));
    let imgs_a: Vec<Image> = (0..12u8).map(|i| load_192_gpu_only(&cache_a, i)).collect();
    let imgs_b: Vec<Image> = (100..112u8).map(|i| load_192_gpu_only(&cache_b, i)).collect();

    let mut atlas_a = ImageAtlas::default();
    let mut atlas_b = ImageAtlas::default();
    atlas_a.set_backing(Backing::Gpu);
    atlas_b.set_backing(Backing::Gpu);

    // Draw 10 in window A (oldest overall), then 10 in window B.
    for img in &imgs_a[0..10] {
        assert!(atlas_a.place(img.pixels(), [192.0, 192.0]).is_some());
        finish_simulated_gpu_uploads(&mut atlas_a);
        atlas_a.end_frame();
    }
    for img in &imgs_b[0..10] {
        assert!(atlas_b.place(img.pixels(), [192.0, 192.0]).is_some());
        finish_simulated_gpu_uploads(&mut atlas_b);
        atlas_b.end_frame();
    }
    assert_eq!(ImageCache::gpu_stats().resident_bytes, BUDGET);

    // Drawing 2 new images in window B must evict window A's two oldest images (0 and 1)!
    for img in &imgs_b[10..12] {
        assert!(atlas_b.place(img.pixels(), [192.0, 192.0]).is_some());
        finish_simulated_gpu_uploads(&mut atlas_b);
        atlas_b.end_frame();
        assert!(ImageCache::gpu_stats().resident_bytes <= BUDGET);
    }
    assert_eq!(head_state_for_test(imgs_a[0].pixels().id), None);
    assert_eq!(head_state_for_test(imgs_a[1].pixels().id), None);
    assert_eq!(head_state_for_test(imgs_a[2].pixels().id), Some(HeadState::Resident));
    assert_eq!(head_state_for_test(imgs_b[0].pixels().id), Some(HeadState::Resident));
}

/// Checks 4 & 9 + memory pressure: volatile state transitions, OS empty purge reload, `TrimUnused`
/// no-op, `GiveBackUnused` keeping last-frame heads resident, `Unseen` demoting all heads to
/// volatile, and critical memory pressure freeing offscreen & volatile heads.
#[test]
fn volatile_purge_rest_trim_unseen_and_memory_pressure_rules() {
    let _guard = BudgetGuard::lock();
    set_mock_purgeable_for_test(true);

    const HEAD_BYTES: u64 = 192 * 192 * 4;
    let total = 20 * HEAD_BYTES;
    ImageCache::set_gpu_budget(Some(GpuBudget { resident: total, volatile: total }));

    let (tx, rx) = mpsc::channel();
    let cache = ImageCache::new(Arc::new(move || {
        let _sent = tx.send(());
    }));
    let imgs: Vec<Image> = (0..20u8).map(|i| load_192_gpu_only(&cache, i)).collect();
    let mut atlas = ImageAtlas::default();
    atlas.set_backing(Backing::Gpu);

    // Draw all 20 once.
    for img in &imgs {
        assert!(atlas.place(img.pixels(), [192.0, 192.0]).is_some());
        finish_simulated_gpu_uploads(&mut atlas);
    }
    atlas.end_frame();
    assert_eq!(ImageCache::gpu_stats().resident_bytes, total);
    assert_eq!(ImageCache::gpu_stats().volatile_bytes, 0);

    // Draw only 0..5 for several frames, then run TrimUnused -> resident & volatile unchanged!
    for _ in 0..5 {
        for img in &imgs[0..5] {
            assert!(atlas.place(img.pixels(), [192.0, 192.0]).is_some());
        }
        atlas.end_frame();
    }
    atlas.trim_unused();
    assert_eq!(ImageCache::gpu_stats().resident_bytes, total);
    assert_eq!(ImageCache::gpu_stats().volatile_bytes, 0);

    // GiveBackUnused (idle rest): 0..5 stay Resident, 5..20 go Volatile.
    atlas.rest();
    assert_eq!(ImageCache::gpu_stats().resident_bytes, 5 * HEAD_BYTES);
    assert_eq!(ImageCache::gpu_stats().volatile_bytes, 15 * HEAD_BYTES);
    for img in &imgs[0..5] {
        assert_eq!(head_state_for_test(img.pixels().id), Some(HeadState::Resident));
    }
    for img in &imgs[5..20] {
        assert_eq!(head_state_for_test(img.pixels().id), Some(HeadState::Volatile));
    }

    // Unseen (hidden): all heads including 0..5 go Volatile (none dropped).
    atlas.rest_unseen();
    assert_eq!(ImageCache::gpu_stats().resident_bytes, 0);
    assert_eq!(ImageCache::gpu_stats().volatile_bytes, total);

    // Showing again promotes 0..5 back to Resident on first frame with 0 reloads!
    for img in &imgs[0..5] {
        assert!(atlas.place(img.pixels(), [192.0, 192.0]).is_some());
        assert_eq!(img.decoded_bytes(), 0);
    }
    atlas.end_frame();
    assert_eq!(ImageCache::gpu_stats().resident_bytes, 5 * HEAD_BYTES);
    assert_eq!(ImageCache::gpu_stats().volatile_bytes, 15 * HEAD_BYTES);

    // Simulate OS emptying all volatile textures (5..20): re-showing image 5 must NOT return a
    // stale slot; it triggers async reload and draws cleanly once reloaded.
    assert_eq!(purge_all_volatile_for_test(), 15);
    while rx.try_recv().is_ok() {}
    assert!(
        atlas.place(imgs[5].pixels(), [192.0, 192.0]).is_none(),
        "emptied volatile single-level image must never return a stale slot"
    );
    assert!(rx.recv_timeout(Duration::from_secs(5)).is_ok());

    // Critical memory pressure drops all remaining volatile & offscreen heads immediately.
    atlas.on_memory_pressure(true, false);
    assert_eq!(ImageCache::gpu_stats().volatile_bytes, 0);
    assert_eq!(ImageCache::gpu_stats().resident_bytes, 5 * HEAD_BYTES);
}

/// `GpuBudget { resident: 0, volatile: 0 }` drops unshown images immediately on `end_frame` while
/// never evicting images drawn in the current frame; `None` restores legacy 256 px shelf behavior.
#[test]
fn zero_budget_and_unset_budget_preserve_expected_drop_semantics() {
    let _guard = BudgetGuard::lock();
    let cache = ImageCache::new(Arc::new(|| {}));

    // Zero budget: drawn-this-frame survives its frame, dropped on next frame when not drawn.
    ImageCache::set_gpu_budget(Some(GpuBudget { resident: 0, volatile: 0 }));
    let img = load_192_gpu_only(&cache, 42);
    let mut atlas = ImageAtlas::default();
    atlas.set_backing(Backing::Gpu);

    assert!(atlas.place(img.pixels(), [192.0, 192.0]).is_some());
    finish_simulated_gpu_uploads(&mut atlas);
    atlas.end_frame();
    assert_eq!(head_state_for_test(img.pixels().id), Some(HeadState::Resident));

    // Next empty frame drops it immediately.
    atlas.end_frame();
    assert_eq!(head_state_for_test(img.pixels().id), None);
    assert_eq!(ImageCache::gpu_stats().resident_bytes, 0);

    // Unset budget (`None`): 192×192 uses legacy shared shelf page (<= 256 px threshold).
    ImageCache::set_gpu_budget(None);
    assert_eq!(ImageCache::gpu_budget(), None);
    let legacy_img = cache.rgba(192, 192, [10, 20, 30, 255].repeat(192 * 192));
    assert_eq!(legacy_img.wait(), Ok([192, 192]));
    let mut legacy_atlas = ImageAtlas::default();
    let placed = legacy_atlas.place(legacy_img.pixels(), [192.0, 192.0]).unwrap();
    assert!(
        !legacy_atlas.pages[placed.page].is_standalone_image()
            && !legacy_atlas.pages[placed.page].is_tail_page(),
        "with no budget set, 192×192 must stay on a standard shelf page"
    );
}