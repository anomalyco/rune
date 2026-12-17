use super::*;
use crate::clock::RationalTime;
use crate::frame::{DisplayGeometry, FrameMemory, VideoFrame};
use crate::native_surface::{ByteFrame, ColorInfo, Format};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

fn make_sample(
    asset: u64,
    pts_ms: i64,
    quality: ThumbnailQuality,
    memory: FrameMemory,
    released: &Arc<AtomicUsize>,
) -> ThumbnailSample {
    let cb = Arc::clone(released);
    let bytes = ByteFrame {
        width: 4,
        height: 4,
        format: Format::Bgra,
        color: ColorInfo::default(),
        planes: [vec![0u8; 64], Vec::new()],
    };
    let frame = VideoFrame::builder_from_bytes(bytes, pts_ms.unsigned_abs())
        .unwrap()
        .resident_memory(memory)
        .on_release(move || {
            cb.fetch_add(1, Ordering::AcqRel);
        })
        .build();
    let geom = DisplayGeometry::from_coded([1920, 1080]).unwrap();
    let layout = resolve_thumbnail_layout(&geom, ThumbnailSizeSpec::fit_square(320)).unwrap();
    let pts = RationalTime::from_millis(pts_ms);
    ThumbnailSample {
        asset_id: ThumbnailAssetId::new(asset),
        requested_pts: pts,
        actual_pts: pts,
        frame,
        layout,
        quality,
    }
}

#[test]
fn lru_eviction_enforces_entry_and_byte_caps_and_respects_recency() {
    let kib = 1024u64;
    let released = Arc::new(AtomicUsize::new(0));
    let spec = ThumbnailSizeSpec::fit_square(320);
    let cache = ThumbnailStripCache::new(ThumbnailCacheBudget::new(4, 300 * kib));

    for i in 0..3 {
        let s = make_sample(1, i * 1000, ThumbnailQuality::Exact, FrameMemory::cpu(100 * kib), &released);
        let key = ThumbnailCacheKey::exact(ThumbnailAssetId::new(1), RationalTime::from_millis(i * 1000), spec);
        assert_eq!(cache.insert(key, s), ThumbnailCacheInsert::Cached { evicted: 0 });
    }
    assert_eq!(cache.stats().resident_entries, 3);
    assert_eq!(cache.stats().resident_memory.cpu_bytes, 300 * kib);

    // `get` promotes entry 0; `peek` does NOT promote entry 1.
    let k0 = ThumbnailCacheKey::exact(ThumbnailAssetId::new(1), RationalTime::from_millis(0), spec);
    let k1 = ThumbnailCacheKey::exact(ThumbnailAssetId::new(1), RationalTime::from_millis(1000), spec);
    let k2 = ThumbnailCacheKey::exact(ThumbnailAssetId::new(1), RationalTime::from_millis(2000), spec);
    let k3 = ThumbnailCacheKey::exact(ThumbnailAssetId::new(1), RationalTime::from_millis(3000), spec);
    drop(cache.get(k0).unwrap());
    drop(cache.peek(k1).unwrap());

    // Inserting entry 3 (100 KiB) evicts entry 1 (least recently used).
    let s3 = make_sample(1, 3000, ThumbnailQuality::Exact, FrameMemory::cpu(100 * kib), &released);
    assert_eq!(cache.insert(k3, s3), ThumbnailCacheInsert::Cached { evicted: 1 });
    assert!(!cache.contains(k1));
    assert!(cache.contains(k0));
    assert!(cache.contains(k2));
    assert!(cache.contains(k3));
    assert_eq!(released.load(Ordering::Acquire), 1);

    // Oversized single sample is rejected and dropped immediately.
    let huge = make_sample(1, 9000, ThumbnailQuality::Exact, FrameMemory::cpu(400 * kib), &released);
    let khuge = ThumbnailCacheKey::exact(ThumbnailAssetId::new(1), RationalTime::from_millis(9000), spec);
    assert_eq!(cache.insert(khuge, huge), ThumbnailCacheInsert::RejectedOverBudget);
    assert_eq!(cache.stats().rejected_over_budget, 1);
    assert_eq!(released.load(Ordering::Acquire), 2);

    // Tightening budget immediately evicts oldest entries.
    let evicted = cache.set_budget(ThumbnailCacheBudget::new(4, 200 * kib));
    assert_eq!(evicted, 1);
    assert_eq!(cache.stats().resident_entries, 2);
    assert_eq!(released.load(Ordering::Acquire), 3);

    // Separate GPU cap is enforced independently.
    let gpu_cache = ThumbnailStripCache::new(
        ThumbnailCacheBudget::new(8, 1024 * kib).with_max_gpu_bytes(150 * kib),
    );
    let g0 = make_sample(2, 0, ThumbnailQuality::Exact, FrameMemory::gpu(100 * kib), &released);
    let g1 = make_sample(2, 1000, ThumbnailQuality::Exact, FrameMemory::gpu(100 * kib), &released);
    assert_eq!(
        gpu_cache.insert(ThumbnailCacheKey::exact(ThumbnailAssetId::new(2), RationalTime::from_millis(0), spec), g0),
        ThumbnailCacheInsert::Cached { evicted: 0 }
    );
    assert_eq!(
        gpu_cache.insert(ThumbnailCacheKey::exact(ThumbnailAssetId::new(2), RationalTime::from_millis(1000), spec), g1),
        ThumbnailCacheInsert::Cached { evicted: 1 }
    );
    assert_eq!(gpu_cache.stats().resident_memory.gpu_bytes, 100 * kib);
}

#[test]
fn exact_insert_replaces_preview_and_eviction_drops_outside_lock() {
    let released = Arc::new(AtomicUsize::new(0));
    let spec = ThumbnailSizeSpec::fit_square(320);
    let cache = ThumbnailStripCache::new(ThumbnailCacheBudget::new(2, 1024 * 1024));
    let asset = ThumbnailAssetId::from_str_hash("shots/sh010/take_01.mov");
    assert_ne!(asset, ThumbnailAssetId::from_str_hash("shots/sh010/take_02.mov"));
    let pts = RationalTime::from_millis(500);

    let prev = make_sample(asset.get(), 500, ThumbnailQuality::KeyframePreview, FrameMemory::cpu(1024), &released);
    assert_eq!(
        cache.insert(ThumbnailCacheKey::preview(asset, pts, spec), prev),
        ThumbnailCacheInsert::Cached { evicted: 0 }
    );

    // `get_best` returns preview when allowed, None when exact-only.
    assert!(cache.get_best(asset, pts, spec, false).is_none());
    let hit_prev = cache.get_best(asset, pts, spec, true).unwrap();
    assert!(hit_prev.quality.is_preview());
    drop(hit_prev);
    assert_eq!(cache.stats().preview_hits, 1);

    // Inserting exact automatically supersedes and releases the preview entry.
    let exact = make_sample(asset.get(), 500, ThumbnailQuality::Exact, FrameMemory::cpu(1024), &released);
    assert_eq!(
        cache.insert(ThumbnailCacheKey::exact(asset, pts, spec), exact),
        ThumbnailCacheInsert::Cached { evicted: 0 }
    );
    assert!(!cache.contains(ThumbnailCacheKey::preview(asset, pts, spec)));
    assert_eq!(cache.stats().resident_entries, 1);
    assert_eq!(released.load(Ordering::Acquire), 1);

    let hit_exact = cache.get_best(asset, pts, spec, true).unwrap();
    assert!(hit_exact.quality.is_exact());
    drop(hit_exact);
    assert_eq!(cache.stats().hits, 1);

    // Re-entering `cache.stats()` from an evicted frame's `on_release` must never deadlock.
    let reentered = Arc::new(AtomicUsize::new(0));
    let cache_cb = cache.clone();
    let reentered_cb = Arc::clone(&reentered);
    let bytes = ByteFrame {
        width: 2,
        height: 2,
        format: Format::Bgra,
        color: ColorInfo::default(),
        planes: [vec![0u8; 16], Vec::new()],
    };
    let frame = VideoFrame::builder_from_bytes(bytes, 77)
        .unwrap()
        .on_release(move || {
            let stats = cache_cb.stats();
            assert_eq!(stats.resident_entries, 0);
            reentered_cb.fetch_add(1, Ordering::AcqRel);
        })
        .build();
    let geom = DisplayGeometry::from_coded([16, 16]).unwrap();
    let layout = resolve_thumbnail_layout(&geom, spec).unwrap();
    let reentrant_sample = ThumbnailSample {
        asset_id: asset,
        requested_pts: RationalTime::from_secs(1),
        actual_pts: RationalTime::from_secs(1),
        frame,
        layout,
        quality: ThumbnailQuality::Exact,
    };
    assert_eq!(
        cache.insert(ThumbnailCacheKey::exact(asset, RationalTime::from_secs(1), spec), reentrant_sample),
        ThumbnailCacheInsert::Cached { evicted: 0 }
    );
    assert_eq!(cache.evict_asset(asset), 2);
    assert_eq!(reentered.load(Ordering::Acquire), 1);
    assert_eq!(cache.clear(), 0);
}