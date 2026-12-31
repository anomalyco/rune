use super::*;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

#[test]
fn request_set_recovers_from_poisoned_entries_and_runs_waker_unlocked() {
    let slot: Arc<OnceLock<Weak<ImageCache>>> = Arc::new(OnceLock::new());
    let slot_for_waker = slot.clone();
    let unlocked_in_waker = Arc::new(AtomicBool::new(false));
    let unlocked_flag = unlocked_in_waker.clone();
    let wakes = Arc::new(AtomicUsize::new(0));
    let wakes_for_waker = wakes.clone();

    let cache = Arc::new(ImageCache::new(Arc::new(move || {
        let count = wakes_for_waker.fetch_add(1, Ordering::SeqCst) + 1;
        if count == 1
            && let Some(cache) = slot_for_waker.get().and_then(Weak::upgrade)
        {
            if !matches!(cache.entries.try_lock(), Err(std::sync::TryLockError::WouldBlock)) {
                unlocked_flag.store(true, Ordering::SeqCst);
            }
            let nested = cache.rgba(1, 1, vec![1, 2, 3, 255]);
            assert_eq!(nested.size(), Some([1, 1]));
        }
    })));
    assert!(slot.set(Arc::downgrade(&cache)).is_ok());

    let cache_to_poison = cache.clone();
    let poisoned = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
        let _guard = cache_to_poison.entries.lock().unwrap();
        panic!("poison ImageCache::entries");
    }));
    assert!(poisoned.is_err());
    assert!(cache.entries.lock().is_err(), "entries mutex should be poisoned");

    let inline = cache.rgba(2, 2, [10, 20, 30, 255].repeat(4));
    assert_eq!(inline.size(), Some([2, 2]));
    assert!(unlocked_in_waker.load(Ordering::SeqCst), "waker must run with entries unlocked");
    assert_eq!(wakes.load(Ordering::SeqCst), 2);

    let hit = cache.rgba(2, 2, [10, 20, 30, 255].repeat(4));
    assert!(Arc::ptr_eq(inline.state(), hit.state()));
    assert_eq!(wakes.load(Ordering::SeqCst), 2, "cache hit must not re-wake");

    let srcset = cache.url_set(&[("https://example.com/pic-320.avif", 320)], 100.0, 1.0);
    assert_eq!(srcset.pixels().source_set(), Some("https://example.com/pic-320.avif 320w"));
}

#[test]
fn try_rgba_into_valid_inline_and_off_thread() {
    let (tx, rx) = mpsc::channel();
    let caller = std::thread::current().id();
    let cache = ImageCache::new(Arc::new(move || {
        tx.send(std::thread::current().id()).ok();
    }));
    let px = Pixels::new();

    // Small image (<= 64x64) finishes inline on the calling thread.
    assert_eq!(cache.try_rgba_into(&px, 16, 16, [255, 0, 0, 255].repeat(16 * 16)), Ok(()));
    assert_eq!(px.size(), (16, 16));
    assert_eq!(rx.try_recv(), Ok(caller));
    let mut atlas = crate::pixels::ImageAtlas::default();
    let placed = atlas.place(&px, [4.0, 4.0]).unwrap();
    assert!(placed.premultiplied);
    assert_eq!((placed.rect[2], placed.rect[3]), (4, 4));

    // Larger image (> 64x64) builds mipmaps off-thread and wakes when ready.
    assert_eq!(cache.try_rgba_into(&px, 128, 128, [0, 255, 0, 255].repeat(128 * 128)), Ok(()));
    let worker = rx.recv_timeout(std::time::Duration::from_secs(30)).unwrap();
    assert_ne!(worker, caller, "128x128 try_rgba_into must build mips off the calling thread");
    assert_eq!(px.size(), (128, 128));

    // Exact MAX_SIDE boundary on width and height succeeds.
    assert_eq!(cache.try_rgba_into(&px, MAX_SIDE, 1, vec![128u8; MAX_SIDE as usize * 4]), Ok(()));
    let _ = rx.recv_timeout(std::time::Duration::from_secs(30)).unwrap();
    assert_eq!(px.size(), (MAX_SIDE, 1));

    assert_eq!(cache.try_rgba_into(&px, 1, MAX_SIDE, vec![128u8; MAX_SIDE as usize * 4]), Ok(()));
    let _ = rx.recv_timeout(std::time::Duration::from_secs(30)).unwrap();
    assert_eq!(px.size(), (1, MAX_SIDE));
}

#[test]
fn try_rgba_into_rejects_mismatched_byte_length_without_modifying_target() {
    let (tx, rx) = mpsc::channel();
    let cache = ImageCache::new(Arc::new(move || {
        tx.send(()).ok();
    }));
    let px = Pixels::new();
    assert_eq!(cache.try_rgba_into(&px, 4, 4, [10, 20, 30, 255].repeat(16)), Ok(()));
    rx.try_recv().unwrap();

    let source_wakes = Arc::new(AtomicUsize::new(0));
    let wakes_c = source_wakes.clone();
    let wake = rune_core::live::Wake::new(Arc::new(move || {
        wakes_c.fetch_add(1, Ordering::SeqCst);
    }));
    let _sub = px.source.subscribe(&wake);
    let sig_before = px.signature();

    // Too short
    assert_eq!(
        cache.try_rgba_into(&px, 4, 4, vec![0u8; 4]),
        Err(RgbaError::ByteLengthMismatch { expected: 64, actual: 4 }),
    );
    // Too long
    assert_eq!(
        cache.try_rgba_into(&px, 4, 4, vec![0u8; 68]),
        Err(RgbaError::ByteLengthMismatch { expected: 64, actual: 68 }),
    );
    // Zero dimensions with non-empty bytes
    assert_eq!(
        cache.try_rgba_into(&px, 0, 0, vec![0u8; 4]),
        Err(RgbaError::ByteLengthMismatch { expected: 0, actual: 4 }),
    );
    assert_eq!(
        cache.try_rgba_into(&px, 0, 16, vec![0u8; 4]),
        Err(RgbaError::ByteLengthMismatch { expected: 0, actual: 4 }),
    );

    assert_eq!(px.size(), (4, 4));
    assert_eq!(px.signature(), sig_before, "rejected call must not bump generation");
    assert_eq!(source_wakes.load(Ordering::SeqCst), 0, "rejected call must not wake target source");
    assert_eq!(rx.try_recv(), Err(mpsc::TryRecvError::Empty), "rejected call must not wake cache");
}

#[test]
fn try_rgba_into_zero_dimensions_with_empty_bytes_clears_target() {
    let (tx, rx) = mpsc::channel();
    let cache = ImageCache::new(Arc::new(move || {
        tx.send(()).ok();
    }));
    let px = Pixels::new();
    let mut atlas = crate::pixels::ImageAtlas::default();

    for (w, h) in [(0, 0), (0, 16), (16, 0)] {
        assert_eq!(cache.try_rgba_into(&px, 4, 4, [255, 0, 0, 255].repeat(16)), Ok(()));
        rx.try_recv().unwrap();
        assert_eq!(px.size(), (4, 4));

        let source_wakes = Arc::new(AtomicUsize::new(0));
        let wakes_c = source_wakes.clone();
        let wake = rune_core::live::Wake::new(Arc::new(move || {
            wakes_c.fetch_add(1, Ordering::SeqCst);
        }));
        let _sub = px.source.subscribe(&wake);

        assert_eq!(cache.try_rgba_into(&px, w, h, Vec::new()), Ok(()));
        assert_eq!(px.size(), (w, h));
        assert_eq!(px.to_rgba(), None);
        assert_eq!(atlas.place(&px, [4.0, 4.0]), None);
        assert_eq!(source_wakes.load(Ordering::SeqCst), 1, "clearing must wake target source");
        assert_eq!(rx.try_recv(), Err(mpsc::TryRecvError::Empty));
    }
}

#[test]
fn try_rgba_into_rejects_oversized_dimensions_without_modifying_target() {
    let (tx, rx) = mpsc::channel();
    let cache = ImageCache::new(Arc::new(move || {
        tx.send(()).ok();
    }));
    let px = Pixels::new();
    assert_eq!(cache.try_rgba_into(&px, 4, 4, [10, 20, 30, 255].repeat(16)), Ok(()));
    rx.try_recv().unwrap();

    let source_wakes = Arc::new(AtomicUsize::new(0));
    let wakes_c = source_wakes.clone();
    let wake = rune_core::live::Wake::new(Arc::new(move || {
        wakes_c.fetch_add(1, Ordering::SeqCst);
    }));
    let _sub = px.source.subscribe(&wake);
    let sig_before = px.signature();

    // Width over MAX_SIDE with matching byte count
    assert_eq!(
        cache.try_rgba_into(&px, MAX_SIDE + 1, 1, vec![0u8; (MAX_SIDE as usize + 1) * 4]),
        Err(RgbaError::DimensionsTooLarge { width: MAX_SIDE + 1, height: 1, max_side: MAX_SIDE }),
    );
    // Height over MAX_SIDE with matching byte count
    assert_eq!(
        cache.try_rgba_into(&px, 1, MAX_SIDE + 1, vec![0u8; (MAX_SIDE as usize + 1) * 4]),
        Err(RgbaError::DimensionsTooLarge { width: 1, height: MAX_SIDE + 1, max_side: MAX_SIDE }),
    );
    // Oversized width even with zero height and empty bytes
    assert_eq!(
        cache.try_rgba_into(&px, MAX_SIDE + 1, 0, Vec::new()),
        Err(RgbaError::DimensionsTooLarge { width: MAX_SIDE + 1, height: 0, max_side: MAX_SIDE }),
    );
    // Overflowing dimensions (u32::MAX * u32::MAX * 4) report DimensionsTooLarge cleanly
    assert_eq!(
        cache.try_rgba_into(&px, u32::MAX, u32::MAX, Vec::new()),
        Err(RgbaError::DimensionsTooLarge { width: u32::MAX, height: u32::MAX, max_side: MAX_SIDE }),
    );

    assert_eq!(px.size(), (4, 4));
    assert_eq!(px.signature(), sig_before, "oversized call must not bump generation");
    assert_eq!(source_wakes.load(Ordering::SeqCst), 0, "oversized call must not wake target source");
    assert_eq!(rx.try_recv(), Err(mpsc::TryRecvError::Empty), "oversized call must not wake cache");
}

#[test]
fn try_rgba_into_error_does_not_supersede_in_flight_update() {
    let (tx, rx) = mpsc::channel();
    let cache = ImageCache::new(Arc::new(move || {
        tx.send(()).ok();
    }));
    let px = Pixels::new();
    let (release, gate) = mpsc::channel();
    let raw: Arc<[u8]> = [0, 128, 255, 255].repeat(128 * 128).into();
    let _ = cache.rgba_into_gated(&px, 128, 128, raw, gate);

    // Rejected calls must not advance the latest-wins ticket of the in-flight frame.
    assert!(cache.try_rgba_into(&px, MAX_SIDE + 1, 1, Vec::new()).is_err());
    assert!(cache.try_rgba_into(&px, 16, 16, vec![0u8; 4]).is_err());

    release.send(()).unwrap();
    rx.recv_timeout(std::time::Duration::from_secs(30)).unwrap();
    assert_eq!(px.size(), (128, 128));
}

#[test]
fn rgba_error_display_and_image_error_conversion() {
    let oversized = RgbaError::DimensionsTooLarge { width: 9000, height: 1200, max_side: MAX_SIDE };
    assert_eq!(oversized.to_string(), "RGBA dimensions 9000x1200 exceed maximum side of 8192 px");
    let as_img: ImageError = oversized.into();
    assert_eq!(as_img.0, oversized.to_string());

    let mismatch = RgbaError::ByteLengthMismatch { expected: 64, actual: 12 };
    assert_eq!(mismatch.to_string(), "RGBA byte length 12 does not match expected 64 bytes");
    let as_img: ImageError = mismatch.into();
    assert_eq!(as_img.0, mismatch.to_string());

    let stopped = RgbaError::WorkerStopped;
    assert_eq!(stopped.to_string(), "image worker stopped");
    let as_img: ImageError = stopped.into();
    assert_eq!(as_img.0, "image worker stopped");

    // Verify std::error::Error trait implementation.
    let err: &dyn std::error::Error = &oversized;
    assert!(err.source().is_none());
}

#[test]
fn transient_bulk_admission_sweeps_dead_entries_and_stays_bounded() {
    // Exercise both miss paths in `request_set`: inline small-RGBA and general worker-queued load.
    for use_inline_rgba in [true, false] {
        let (tx, rx) = mpsc::channel();
        let cache = ImageCache::new(Arc::new(move || {
            tx.send(()).ok();
        }));
        for i in 0u32..200 {
            let img = if use_inline_rgba {
                cache.rgba(1, 1, i.to_le_bytes().to_vec())
            } else {
                cache.load(i.to_le_bytes().as_slice())
            };
            // Wait for the waker so any worker thread has finished and dropped its temporary `Arc<State>`.
            rx.recv_timeout(std::time::Duration::from_secs(30)).unwrap();
            let id = img.id();
            drop(img);

            let entries = cache.entries.lock().unwrap();
            assert!(
                entries.get(&id).and_then(Weak::upgrade).is_none(),
                "dropped handle must release strong State immediately",
            );
            assert!(
                entries.len() <= MIN_SWEEP_INTERVAL + 1,
                "entries.len() {} exceeded bound after {} transient misses (inline={use_inline_rgba})",
                entries.len(),
                i + 1,
            );
        }

        let entries = cache.entries.lock().unwrap();
        // 200 misses at a floor interval of 64 triggers 3 sweeps (at 64, 128, 192), not 200.
        assert_eq!(entries.sweeps(), 200 / MIN_SWEEP_INTERVAL);
        assert!(entries.len() <= MIN_SWEEP_INTERVAL + 1);
    }
}

#[test]
fn large_live_set_scales_sweep_threshold_and_reclaims_transient_entries() {
    let (tx, rx) = mpsc::channel();
    let cache = ImageCache::new(Arc::new(move || {
        tx.send(()).ok();
    }));
    let mut live: Vec<(u32, Image)> = Vec::with_capacity(640);
    for i in 0u32..640 {
        let img = if i % 2 == 0 {
            cache.rgba(1, 1, i.to_le_bytes().to_vec())
        } else {
            cache.load(i.to_le_bytes().as_slice())
        };
        live.push((i, img));
    }
    for _ in 0..640 {
        rx.recv_timeout(std::time::Duration::from_secs(30)).unwrap();
    }

    let sweeps_after_live = {
        let entries = cache.entries.lock().unwrap();
        assert_eq!(entries.len(), 640);
        // Amortized sweeps over 640 live inserts: 8 at interval 64 (up to 512) + 1 at 584 = 9.
        assert_eq!(entries.sweeps(), 9, "bulk admission must not sweep on every miss");
        entries.sweeps()
    };

    // Cache hits must not increment the miss counter or trigger sweeps.
    for (i, handle) in &live {
        let hit = if i % 2 == 0 {
            cache.rgba(1, 1, i.to_le_bytes().to_vec())
        } else {
            cache.load(i.to_le_bytes().as_slice())
        };
        assert!(Arc::ptr_eq(handle.state(), hit.state()));
    }
    assert_eq!(cache.entries.lock().unwrap().sweeps(), sweeps_after_live);

    // Advance to the next sweep boundary so we measure a full scaled interval from 0 inserts.
    let mut next_transient = 10_000u32;
    while cache.entries.lock().unwrap().sweeps() == sweeps_after_live {
        let transient = cache.rgba(1, 1, next_transient.to_le_bytes().to_vec());
        rx.recv_timeout(std::time::Duration::from_secs(30)).unwrap();
        drop(transient);
        next_transient += 1;
    }
    let sweeps_at_boundary = cache.entries.lock().unwrap().sweeps();
    assert_eq!(cache.entries.lock().unwrap().len(), 641);

    // With 640 live entries, threshold is len / 8 (>= 80 > 64), so 64 misses must not sweep yet.
    for _ in 0..MIN_SWEEP_INTERVAL {
        let transient = cache.load(next_transient.to_le_bytes().as_slice());
        rx.recv_timeout(std::time::Duration::from_secs(30)).unwrap();
        drop(transient);
        next_transient += 1;
    }
    {
        let entries = cache.entries.lock().unwrap();
        assert_eq!(
            entries.sweeps(),
            sweeps_at_boundary,
            "640-entry live set must scale sweep threshold above MIN_SWEEP_INTERVAL (64)",
        );
        assert_eq!(entries.len(), 641 + MIN_SWEEP_INTERVAL);
    }

    // Continuing past the scaled len / 8 threshold triggers a sweep that reclaims transient entries
    // while keeping every live handle intact.
    for _ in 0..40 {
        let transient = cache.rgba(1, 1, next_transient.to_le_bytes().to_vec());
        rx.recv_timeout(std::time::Duration::from_secs(30)).unwrap();
        drop(transient);
        next_transient += 1;
    }
    {
        let entries = cache.entries.lock().unwrap();
        assert_eq!(entries.sweeps(), sweeps_at_boundary + 1);
        assert!(
            entries.len() < 640 + MIN_SWEEP_INTERVAL,
            "scaled sweep must reclaim transient dead weak entries (len={})",
            entries.len(),
        );
    }

    // Every live handle must still deduplicate in the cache after the sweep.
    for (i, handle) in &live {
        let hit = if i % 2 == 0 {
            cache.rgba(1, 1, i.to_le_bytes().to_vec())
        } else {
            cache.load(i.to_le_bytes().as_slice())
        };
        assert!(Arc::ptr_eq(handle.state(), hit.state()));
    }

    // Dropping the live set frees States immediately and the next sweep reclaims entries + capacity.
    let peak_capacity = cache.entries.lock().unwrap().capacity();
    let sample_id = live[0].1.id();
    drop(live);
    assert!(cache.entries.lock().unwrap().get(&sample_id).and_then(Weak::upgrade).is_none());

    let sweeps_before_reclaim = cache.entries.lock().unwrap().sweeps();
    while cache.entries.lock().unwrap().sweeps() == sweeps_before_reclaim {
        let transient = cache.rgba(1, 1, next_transient.to_le_bytes().to_vec());
        rx.recv_timeout(std::time::Duration::from_secs(30)).unwrap();
        drop(transient);
        next_transient += 1;
    }
    let entries = cache.entries.lock().unwrap();
    assert_eq!(entries.len(), 1, "sweep after dropping live set must reclaim all dead entries");
    assert!(
        entries.capacity() < peak_capacity,
        "sweep after large live set drops should shrink table capacity ({} < {})",
        entries.capacity(),
        peak_capacity,
    );
}

fn encode_test_png(width: u32, height: u32, rgba: [u8; 4]) -> Vec<u8> {
    crate::test_fixtures::encode_png_solid(width, height, rgba)
}

struct CountingBytes {
    bytes: Vec<u8>,
    conversions: Arc<AtomicUsize>,
}

impl From<CountingBytes> for Arc<[u8]> {
    fn from(value: CountingBytes) -> Self {
        value.conversions.fetch_add(1, Ordering::SeqCst);
        value.bytes.into()
    }
}

struct NeverConvert;

impl From<NeverConvert> for Arc<[u8]> {
    fn from(_: NeverConvert) -> Self {
        panic!("Into<Arc<[u8]>> must not be invoked on an ImageCache::load_keyed hit")
    }
}

#[test]
fn load_keyed_deduplicates_in_o1_without_converting_bytes_on_hit() {
    let (tx, rx) = mpsc::channel();
    let caller = std::thread::current().id();
    let cache = ImageCache::new(Arc::new(move || {
        tx.send(std::thread::current().id()).ok();
    }));

    let png = encode_test_png(16, 8, [20, 120, 220, 255]);
    let key: ImageId = [0x42; 32];
    let conversions = Arc::new(AtomicUsize::new(0));

    let first = cache.load_keyed(key, CountingBytes { bytes: png.clone(), conversions: conversions.clone() });
    assert_eq!(conversions.load(Ordering::SeqCst), 1, "cache miss converts bytes once");
    let worker = rx.recv_timeout(std::time::Duration::from_secs(30)).unwrap();
    assert_ne!(worker, caller, "load_keyed decode must run off the calling thread");
    assert_eq!(first.wait(), Ok([16, 8]));

    let sweeps_before = cache.entries.lock().unwrap().sweeps();
    let len_before = cache.entries.lock().unwrap().len();

    // Cache hit with a counting wrapper must not convert bytes, re-wake, or bump sweeps.
    let hit_counted = cache.load_keyed(key, CountingBytes { bytes: png, conversions: conversions.clone() });
    assert!(Arc::ptr_eq(first.state(), hit_counted.state()));
    assert_eq!(first.id(), hit_counted.id());
    assert_eq!(conversions.load(Ordering::SeqCst), 1, "cache hit must not invoke Into<Arc<[u8]>>");

    // Cache hit with a panicking Into<Arc<[u8]>> proves zero-copy O(1) lookup.
    let hit_never = cache.load_keyed(key, NeverConvert);
    assert!(Arc::ptr_eq(first.state(), hit_never.state()));
    assert_eq!(rx.try_recv(), Err(mpsc::TryRecvError::Empty), "cache hit must not re-wake");
    assert_eq!(cache.entries.lock().unwrap().sweeps(), sweeps_before);
    assert_eq!(cache.entries.lock().unwrap().len(), len_before);
}

#[test]
fn load_keyed_is_domain_separated_from_load_and_distinct_keys() {
    let cache = ImageCache::new(Arc::new(|| {}));
    let png = encode_test_png(12, 10, [200, 50, 80, 255]);

    let unkeyed = cache.load(png.clone());
    // Even passing load()'s own derived ImageId or raw BLAKE3(bytes) as the caller key must not collide.
    let keyed_same_id = cache.load_keyed(unkeyed.id(), png.clone());
    let keyed_raw_hash = cache.load_keyed(*rune_core::blake3::hash(&png).as_bytes(), png.clone());
    let keyed_other = cache.load_keyed([0x99; 32], png);

    assert_eq!(unkeyed.wait(), Ok([12, 10]));
    assert_eq!(keyed_same_id.wait(), Ok([12, 10]));
    assert_eq!(keyed_raw_hash.wait(), Ok([12, 10]));
    assert_eq!(keyed_other.wait(), Ok([12, 10]));

    assert_ne!(unkeyed.id(), keyed_same_id.id());
    assert_ne!(unkeyed.id(), keyed_raw_hash.id());
    assert_ne!(keyed_same_id.id(), keyed_raw_hash.id());
    assert_ne!(keyed_raw_hash.id(), keyed_other.id());
    assert!(!Arc::ptr_eq(unkeyed.state(), keyed_same_id.state()));
    assert!(!Arc::ptr_eq(unkeyed.state(), keyed_raw_hash.state()));
    assert!(!Arc::ptr_eq(keyed_raw_hash.state(), keyed_other.state()));
}

#[test]
fn load_keyed_with_limits_shares_default_and_isolates_tighter_limits() {
    let cache = ImageCache::new(Arc::new(|| {}));
    let png = encode_test_png(32, 16, [40, 80, 120, 255]);
    let key: ImageId = [0x11; 32];

    // Keep rejected preview handles alive to verify they never poison full-budget loads.
    let tight_side = ImageLimits::new().with_max_side(31);
    let rej_side = cache.load_keyed_with_limits(key, png.clone(), tight_side);
    let rej_pixels = cache.load_keyed_with_limits(key, png.clone(), ImageLimits::new().with_max_pixels(32 * 16 - 1));
    let rej_alloc = cache.load_keyed_with_limits(key, png.clone(), ImageLimits::new().with_max_alloc(32 * 16 * 4 - 1));
    assert!(rej_side.wait().is_err());
    assert!(rej_pixels.wait().is_err());
    assert!(rej_alloc.wait().is_err());

    // Repeated call with the same tight limit hits cache in O(1) without converting bytes.
    let rej_side_hit = cache.load_keyed_with_limits(key, NeverConvert, tight_side);
    assert!(Arc::ptr_eq(rej_side.state(), rej_side_hit.state()));

    // Full-budget load_keyed succeeds even while tight-limit rejections remain live.
    let full = cache.load_keyed(key, png.clone());
    assert_eq!(full.wait(), Ok([32, 16]));

    // Default limits delegate to load_keyed and hit the live entry without converting bytes.
    let default_hit = cache.load_keyed_with_limits(key, NeverConvert, ImageLimits::default());
    assert!(Arc::ptr_eq(full.state(), default_hit.state()));
    assert_eq!(full.id(), default_hit.id());

    // Exact custom limits succeed under their own key, hit without converting bytes, and stay
    // domain-separated from load_with_limits.
    let exact = ImageLimits::new().with_max_side(32).with_max_pixels(32 * 16).with_max_alloc(32 * 16 * 4);
    let keyed_exact = cache.load_keyed_with_limits(key, png.clone(), exact);
    assert_eq!(keyed_exact.wait(), Ok([32, 16]));
    assert_ne!(keyed_exact.id(), full.id());
    let keyed_exact_hit = cache.load_keyed_with_limits(key, NeverConvert, exact);
    assert!(Arc::ptr_eq(keyed_exact.state(), keyed_exact_hit.state()));

    let unkeyed_exact = cache.load_with_limits(png, exact);
    assert_eq!(unkeyed_exact.wait(), Ok([32, 16]));
    assert_ne!(keyed_exact.id(), unkeyed_exact.id());
    assert!(!Arc::ptr_eq(keyed_exact.state(), unkeyed_exact.state()));

    #[cfg(feature = "svg")]
    {
        let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="8"><rect width="16" height="8" fill="#000"/></svg>"##;
        let svg_key: ImageId = [0x22; 32];
        assert!(cache.load_keyed_with_limits(svg_key, &svg[..], ImageLimits::new().with_max_pixels(511)).wait().is_err());
        assert_eq!(cache.load_keyed_with_limits(svg_key, &svg[..], ImageLimits::new().with_max_pixels(512)).wait(), Ok([32, 16]));
    }
}

#[test]
fn load_keyed_eviction_reload_invalidation_and_poison_recovery() {
    let cache = Arc::new(ImageCache::new(Arc::new(|| {})));
    let png_a = encode_test_png(16, 8, [255, 0, 0, 255]);
    let png_b = encode_test_png(24, 12, [0, 255, 0, 255]);
    let key_v1: ImageId = [0x01; 32];
    let key_v2: ImageId = [0x02; 32];

    let img_v1 = cache.load_keyed(key_v1, png_a);
    assert_eq!(img_v1.wait(), Ok([16, 8]));
    let id_v1 = img_v1.id();

    // Key-based invalidation: a new key admits updated bytes immediately while v1 stays live.
    let img_v2 = cache.load_keyed(key_v2, png_b.clone());
    assert_eq!(img_v2.wait(), Ok([24, 12]));
    assert_ne!(id_v1, img_v2.id());
    assert!(!Arc::ptr_eq(img_v1.state(), img_v2.state()));

    // Image::wait wakes on the condvar inside State::finish before the worker drops its temporary
    // Image(Arc<State>) handle at the end of the statement, so allow the worker to release it.
    let wait_evicted = |id: ImageId| {
        for _ in 0..2000 {
            if cache.entries.lock().unwrap().get(&id).and_then(Weak::upgrade).is_none() {
                return;
            }
            std::thread::yield_now();
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert!(
            cache.entries.lock().unwrap().get(&id).and_then(Weak::upgrade).is_none(),
            "dropped handle must release strong State promptly",
        );
    };

    // Eviction & re-load: dropping all handles for key_v1 releases the cached State so a fresh
    // load_keyed under key_v1 converts and decodes the new payload.
    drop(img_v1);
    wait_evicted(id_v1);

    let conversions = Arc::new(AtomicUsize::new(0));
    let reloaded = cache.load_keyed(key_v1, CountingBytes { bytes: png_b.clone(), conversions: conversions.clone() });
    assert_eq!(conversions.load(Ordering::SeqCst), 1, "re-load after eviction must convert new bytes");
    assert_eq!(reloaded.id(), id_v1, "derived cache id for key_v1 stays deterministic");
    assert_eq!(reloaded.wait(), Ok([24, 12]));

    // Same eviction & re-load guarantee for load_keyed_with_limits (recovering after a failed load drops).
    let custom = ImageLimits::new().with_max_side(64);
    let bad = cache.load_keyed_with_limits(key_v1, b"not an image".as_slice(), custom);
    assert!(bad.wait().is_err());
    let bad_id = bad.id();
    drop(bad);
    wait_evicted(bad_id);
    let fixed = cache.load_keyed_with_limits(key_v1, png_b, custom);
    assert_eq!(fixed.id(), bad_id);
    assert_eq!(fixed.wait(), Ok([24, 12]));

    // Poisoned entries mutex still serves O(1) cache hits without panicking.
    let cache_to_poison = cache.clone();
    let poisoned = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
        let _guard = cache_to_poison.entries.lock().unwrap();
        panic!("poison ImageCache::entries");
    }));
    assert!(poisoned.is_err());
    assert!(cache.entries.lock().is_err());
    let hit_after_poison = cache.load_keyed(key_v1, NeverConvert);
    assert!(Arc::ptr_eq(reloaded.state(), hit_after_poison.state()));
}

#[test]
fn load_resized_and_file_resized_preserve_intrinsic_size_and_clamp_target_dimensions() {
    use crate::SurfaceFit;

    let cache = ImageCache::new(Arc::new(|| {}));
    // 400x200 (2:1) PNG.
    let png = encode_test_png(400, 200, [40, 140, 220, 255]);

    // 1. Fit into non-square 150x40 pt @ 2x (300x80 px) -> 160x80 px, intrinsic stays 400x200.
    let fit_wide = cache.load_resized(png.clone(), [150.0, 40.0], 2.0, SurfaceFit::Fit);
    assert_eq!(fit_wide.wait(), Ok([160, 80]));
    assert_eq!(fit_wide.size(), Some([160, 80]));
    assert_eq!(fit_wide.intrinsic_size(), Some([400.0, 200.0]));

    // Identical physical target + fit deduplicates to the same State.
    let fit_wide_same = cache.load_resized(png.clone(), [300.0, 80.0], 1.0, SurfaceFit::Fit);
    assert!(Arc::ptr_eq(fit_wide.state(), fit_wide_same.state()));

    // 2. Fill a 100x60 pt @ 2x (200x120 px) card -> 240x120 px (covers both axes at 1:1 Retina).
    let fill_card = cache.load_resized(png.clone(), [100.0, 60.0], 2.0, SurfaceFit::Fill);
    assert_eq!(fill_card.wait(), Ok([240, 120]));
    assert_eq!(fill_card.intrinsic_size(), Some([400.0, 200.0]));
    assert!(!Arc::ptr_eq(fit_wide.state(), fill_card.state()));

    // 3. Stretch into 80x50 pt @ 2x (160x100 px) -> exact 160x100 px, intrinsic stays 400x200.
    let stretched = cache.load_resized(png.clone(), [80.0, 50.0], 2.0, SurfaceFit::Stretch);
    assert_eq!(stretched.wait(), Ok([160, 100]));
    assert_eq!(stretched.intrinsic_size(), Some([400.0, 200.0]));

    // 4. Never upscales when source already fits target box.
    let no_up = cache.load_resized(png.clone(), [500.0, 500.0], 2.0, SurfaceFit::Fit);
    assert_eq!(no_up.wait(), Ok([400, 200]));
    assert_eq!(no_up.intrinsic_size(), Some([400.0, 200.0]));

    // 5. File-backed `file_resized` matches `load_resized` semantics and preserves intrinsic_size.
    let path = std::env::temp_dir().join(format!("rune-file-resized-{}.png", std::process::id()));
    std::fs::write(&path, &png).expect("write temp png");
    let file_fit = cache.file_resized(&path, [150.0, 40.0], 2.0, SurfaceFit::Fit);
    let file_fill = cache.file_resized(&path, [100.0, 60.0], 2.0, SurfaceFit::Fill);
    assert_eq!(file_fit.wait(), Ok([160, 80]));
    assert_eq!(file_fit.intrinsic_size(), Some([400.0, 200.0]));
    assert_eq!(file_fill.wait(), Ok([240, 120]));
    assert_eq!(file_fill.intrinsic_size(), Some([400.0, 200.0]));
    std::fs::remove_file(&path).ok();
}

#[test]
fn load_resized_and_file_resized_round_to_nearest_drawn_pixel() {
    use crate::place::{SurfaceFit, SurfacePlace, placement_px};

    let cache = ImageCache::new(Arc::new(|| {}));
    let png = encode_test_png(400, 400, [40, 140, 220, 255]);
    let path =
        std::env::temp_dir().join(format!("rune-file-resized-round-{}.png", std::process::id()));
    std::fs::write(&path, &png).expect("write temp png");

    // 101 pt @ 1.25x = 126.25 px, which draws at 126 px (not 127 px from ceil).
    // 101.2 pt @ 1.25x = 126.5 px and 126.499 pt @ 1x (126.5 on the 1/64 px grid) snap to 127 px.
    for (size_pt, scale, expected) in [
        ([101.0, 101.0], 1.25, [126, 126]),
        ([101.2, 101.2], 1.25, [127, 127]),
        ([126.499, 126.499], 1.0, [127, 127]),
    ] {
        let mem = cache.load_resized(png.clone(), size_pt, scale, SurfaceFit::Fit);
        let file = cache.file_resized(&path, size_pt, scale, SurfaceFit::Fit);
        assert_eq!(mem.wait(), Ok(expected), "load_resized {size_pt:?} @ {scale}");
        assert_eq!(file.wait(), Ok(expected), "file_resized {size_pt:?} @ {scale}");
        let (rect, _) = placement_px(
            Some(SurfaceFit::Fit),
            SurfacePlace::CENTRED,
            size_pt,
            (expected[0], expected[1]),
            scale,
            1.0,
        )
        .expect("finite placement");
        assert_eq!([rect[2], rect[3]], [expected[0] as f32, expected[1] as f32]);
    }

    // Fractional target deduplicates with the matching exact device-pixel target.
    let frac = cache.file_resized(&path, [101.0, 101.0], 1.25, SurfaceFit::Fit);
    let exact = cache.file_resized(&path, [126.0, 126.0], 1.0, SurfaceFit::Fit);
    assert!(Arc::ptr_eq(frac.state(), exact.state()));

    // Non-square Stretch and Fill also round each axis to the nearest drawn pixel (126.25 x 63.125).
    let stretched = cache.file_resized(&path, [101.0, 50.5], 1.25, SurfaceFit::Stretch);
    let filled = cache.file_resized(&path, [101.0, 50.5], 1.25, SurfaceFit::Fill);
    assert_eq!(stretched.wait(), Ok([126, 63]));
    assert_eq!(filled.wait(), Ok([126, 126]));

    // Non-positive and non-finite inputs clamp safely to 1 px.
    for (pt, scale) in [(0.0, 2.0), (-8.0, 2.0), (8.0, -2.0), (f32::NAN, 2.0), (f32::INFINITY, 2.0)]
    {
        let img = cache.load_resized(png.clone(), [pt, pt], scale, SurfaceFit::Fit);
        assert_eq!(img.wait(), Ok([1, 1]), "edge {pt} @ {scale}");
    }

    std::fs::remove_file(&path).ok();
}

#[test]
fn with_default_limits_applies_to_cache_loads_without_affecting_default_caches() {
    use crate::SurfaceFit;

    let default_cache = ImageCache::new(Arc::new(|| {}));
    assert_eq!(default_cache.default_limits(), ImageLimits::new());

    let strict_limits = ImageLimits::new()
        .with_gpu_only(true)
        .with_first_frame_only(true)
        .with_mips(false);
    let gpu_cache = ImageCache::new(Arc::new(|| {})).with_default_limits(strict_limits);
    assert_eq!(gpu_cache.default_limits(), strict_limits);

    let png = encode_test_png(64, 32, [90, 160, 210, 255]);
    let path = std::env::temp_dir().join(format!("rune-default-limits-{}.png", std::process::id()));
    std::fs::write(&path, &png).expect("write temp png");

    // Default cache retains full mip chain and CPU backing.
    let img_default = default_cache.file(&path, 32.0, 1.0);
    assert_eq!(img_default.wait(), Ok([64, 32]));
    assert!(matches!(img_default.decoded_slot(), Some(Ok(crate::DecodedSlot::Retained(_)))));
    assert!(img_default.mip_count() > 1);

    // Configured cache applies `gpu_only(true)` + `mips(false)` automatically to `file`,
    // `file_resized`, and `load` without requiring per-call `*_with_limits`.
    let img_gpu = gpu_cache.file(&path, 32.0, 1.0);
    assert_eq!(img_gpu.wait(), Ok([64, 32]));
    assert!(matches!(img_gpu.decoded_slot(), Some(Ok(crate::DecodedSlot::GpuOnly(_)))));
    assert_eq!(img_gpu.mip_count(), 1);

    let img_gpu_resized = gpu_cache.file_resized(&path, [32.0, 16.0], 1.0, SurfaceFit::Fit);
    assert_eq!(img_gpu_resized.wait(), Ok([32, 16]));
    assert_eq!(img_gpu_resized.intrinsic_size(), Some([64.0, 32.0]));
    assert!(matches!(img_gpu_resized.decoded_slot(), Some(Ok(crate::DecodedSlot::GpuOnly(_)))));

    // Explicit `*_with_limits(..., ImageLimits::new())` overrides cache defaults cleanly.
    let img_override = gpu_cache.file_with_limits(&path, 32.0, 1.0, ImageLimits::new());
    assert_eq!(img_override.wait(), Ok([64, 32]));
    assert!(matches!(img_override.decoded_slot(), Some(Ok(crate::DecodedSlot::Retained(_)))));
    assert!(img_override.mip_count() > 1);

    // Explicit `load_with_limits(..., ImageLimits::new())` also overrides without recursing.
    let bytes_override = gpu_cache.load_with_limits(png, ImageLimits::new());
    assert_eq!(bytes_override.wait(), Ok([64, 32]));
    assert!(matches!(bytes_override.decoded_slot(), Some(Ok(crate::DecodedSlot::Retained(_)))));

    #[cfg(feature = "gif")]
    {
        let gif = crate::test_fixtures::encode_gif_solid_frames(
            16,
            16,
            &[([255, 0, 0, 255], 100), ([0, 255, 0, 255], 100)],
            false,
        );
        let anim_default = default_cache.load(gif.clone());
        assert_eq!(anim_default.wait(), Ok([16, 16]));
        assert!(anim_default.is_animated());

        let anim_first_only = gpu_cache.load(gif);
        assert_eq!(anim_first_only.wait(), Ok([16, 16]));
        assert!(!anim_first_only.is_animated(), "default_limits.first_frame_only(true) must decode frame 0 still");
    }

    std::fs::remove_file(&path).ok();
}

#[cfg(feature = "svg")]
#[test]
fn svg_load_resized_stretch_and_load_mime_honor_default_limits() {
    use crate::SurfaceFit;

    let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="8"><rect width="16" height="8" fill="#123456"/></svg>"##;

    // SurfaceFit::Stretch on SVG must produce exact rectangular target dimensions while keeping
    // the SVG document's intrinsic size.
    let cache = ImageCache::new(Arc::new(|| {}));
    let stretched = cache.load_resized(&svg[..], [30.0, 20.0], 2.0, SurfaceFit::Stretch);
    assert_eq!(stretched.wait(), Ok([60, 40]));
    assert_eq!(stretched.intrinsic_size(), Some([16.0, 8.0]));

    // SurfaceFit::ScaleDown caps SVG rasterization at the default preflight raster size (2x
    // intrinsic, matching `ImageCache::load`, rather than `Fit`'s 48x24) and shrinks when smaller.
    let capped = cache.load_resized(&svg[..], [32.0, 12.0], 2.0, SurfaceFit::ScaleDown);
    assert_eq!(capped.wait(), Ok([32, 16]));
    assert_eq!(capped.intrinsic_size(), Some([16.0, 8.0]));
    let shrunk = cache.load_resized(&svg[..], [8.0, 8.0], 1.0, SurfaceFit::ScaleDown);
    assert_eq!(shrunk.wait(), Ok([8, 4]));
    assert_eq!(shrunk.intrinsic_size(), Some([16.0, 8.0]));

    // `load_mime("image/svg+xml")` must honor `ImageCache::with_default_limits`.
    let gpu_limits = ImageLimits::new().with_gpu_only(true).with_mips(false);
    let gpu_cache = ImageCache::new(Arc::new(|| {})).with_default_limits(gpu_limits);
    let mime_svg = gpu_cache.load_mime(&svg[..], "image/svg+xml; charset=utf-8", 16.0, 2.0);
    assert_eq!(mime_svg.wait(), Ok([32, 16]));
    assert_eq!(mime_svg.intrinsic_size(), Some([16.0, 8.0]));
    assert!(matches!(mime_svg.decoded_slot(), Some(Ok(crate::DecodedSlot::GpuOnly(_)))));
    assert_eq!(mime_svg.mip_count(), 1);
}

#[test]
fn rgba_keyed_deduplicates_in_o1_without_converting_bytes_on_hit() {
    let (tx, rx) = mpsc::channel();
    let caller = std::thread::current().id();
    let cache = ImageCache::new(Arc::new(move || {
        tx.send(std::thread::current().id()).ok();
    }));

    // Large RGBA (> INLINE_RGBA_PIXELS) builds mips off the calling thread.
    let large_pixels = [30u8, 140, 210, 255].repeat(128 * 128);
    let large_key: ImageId = [0x43; 32];
    let conversions = Arc::new(AtomicUsize::new(0));

    let first = cache.rgba_keyed(
        large_key,
        128,
        128,
        CountingBytes { bytes: large_pixels.clone(), conversions: conversions.clone() },
    );
    assert_eq!(conversions.load(Ordering::SeqCst), 1, "cache miss converts bytes once");
    let worker = rx.recv_timeout(std::time::Duration::from_secs(30)).unwrap();
    assert_ne!(worker, caller, "large rgba_keyed decode must run off the calling thread");
    assert_eq!(first.wait(), Ok([128, 128]));
    assert!(first.is_ready());
    let (w, h, out) = first.to_rgba().unwrap();
    assert_eq!((w, h), (128, 128));
    assert_eq!(&out[..4], &[30, 140, 210, 255]);

    let sweeps_before = cache.entries.lock().unwrap().sweeps();
    let len_before = cache.entries.lock().unwrap().len();

    // Cache hit must not convert bytes, re-wake, or bump sweeps/entries.
    let hit_counted = cache.rgba_keyed(
        large_key,
        128,
        128,
        CountingBytes { bytes: large_pixels, conversions: conversions.clone() },
    );
    assert!(Arc::ptr_eq(first.state(), hit_counted.state()));
    assert_eq!(first.id(), hit_counted.id());
    assert_eq!(conversions.load(Ordering::SeqCst), 1, "cache hit must not invoke Into<Arc<[u8]>>");

    // Cache hit with a panicking Into<Arc<[u8]>> proves O(1) lookup without reading/converting bytes.
    let hit_never = cache.rgba_keyed(large_key, 0, 0, NeverConvert);
    assert!(Arc::ptr_eq(first.state(), hit_never.state()));
    assert_eq!(rx.try_recv(), Err(mpsc::TryRecvError::Empty), "cache hit must not re-wake");
    assert_eq!(cache.entries.lock().unwrap().sweeps(), sweeps_before);
    assert_eq!(cache.entries.lock().unwrap().len(), len_before);

    // Small RGBA (<= INLINE_RGBA_PIXELS) finishes inline on the calling thread and hits in O(1).
    let small_key: ImageId = [0x44; 32];
    let small = cache.rgba_keyed(small_key, 4, 4, vec![200u8; 4 * 4 * 4]);
    assert!(small.is_ready(), "small rgba_keyed must finish inline like rgba");
    assert_eq!(small.wait(), Ok([4, 4]));
    let small_hit = cache.rgba_keyed(small_key, 4, 4, NeverConvert);
    assert!(Arc::ptr_eq(small.state(), small_hit.state()));
}

#[test]
fn rgba_keyed_is_domain_separated_from_rgba_load_keyed_and_distinct_keys() {
    let cache = ImageCache::new(Arc::new(|| {}));
    let rgba_bytes = [200u8, 50, 80, 255].repeat(12 * 10);
    let png = encode_test_png(12, 10, [200, 50, 80, 255]);
    let shared_key: ImageId = [0x55; 32];

    let unkeyed_rgba = cache.rgba(12, 10, rgba_bytes.clone());
    let keyed_encoded = cache.load_keyed(shared_key, png);
    let keyed_rgba = cache.rgba_keyed(shared_key, 12, 10, rgba_bytes.clone());
    // Even passing another method's derived ImageId as the caller key must not collide.
    let keyed_from_rgba_id = cache.rgba_keyed(unkeyed_rgba.id(), 12, 10, rgba_bytes.clone());
    let keyed_from_load_id = cache.rgba_keyed(keyed_encoded.id(), 12, 10, rgba_bytes.clone());
    let keyed_other = cache.rgba_keyed([0x99; 32], 12, 10, rgba_bytes);

    let all = [
        &unkeyed_rgba,
        &keyed_encoded,
        &keyed_rgba,
        &keyed_from_rgba_id,
        &keyed_from_load_id,
        &keyed_other,
    ];
    for img in all {
        assert_eq!(img.wait(), Ok([12, 10]));
    }
    for (i, a) in all.iter().enumerate() {
        for b in &all[i + 1..] {
            assert_ne!(a.id(), b.id());
            assert!(!Arc::ptr_eq(a.state(), b.state()));
        }
    }
}

#[test]
fn rgba_keyed_eviction_reload_errors_and_poison_recovery() {
    let cache = Arc::new(ImageCache::new(Arc::new(|| {})));
    let px_a = [255u8, 0, 0, 255].repeat(16 * 8);
    let px_b = [0u8, 255, 0, 255].repeat(24 * 12);
    let key_v1: ImageId = [0x61; 32];
    let key_v2: ImageId = [0x62; 32];

    let img_v1 = cache.rgba_keyed(key_v1, 16, 8, px_a);
    assert_eq!(img_v1.wait(), Ok([16, 8]));
    let id_v1 = img_v1.id();

    let img_v2 = cache.rgba_keyed(key_v2, 24, 12, px_b.clone());
    assert_eq!(img_v2.wait(), Ok([24, 12]));
    assert_ne!(id_v1, img_v2.id());

    // Dropping all handles for key_v1 releases the cached State so a fresh call reloads.
    drop(img_v1);
    let conversions = Arc::new(AtomicUsize::new(0));
    let reloaded = cache.rgba_keyed(
        key_v1,
        24,
        12,
        CountingBytes { bytes: px_b.clone(), conversions: conversions.clone() },
    );
    assert_eq!(conversions.load(Ordering::SeqCst), 1, "re-load after drop must convert new bytes");
    assert_eq!(reloaded.id(), id_v1, "derived cache id for key_v1 stays deterministic");
    assert_eq!(reloaded.wait(), Ok([24, 12]));

    // Explicit eviction removes the cached entry while keeping existing handles valid.
    assert!(cache.evict(id_v1));
    let after_evict = cache.rgba_keyed(key_v1, 24, 12, px_b);
    assert_eq!(after_evict.id(), id_v1);
    assert!(!Arc::ptr_eq(reloaded.state(), after_evict.state()));
    assert_eq!(after_evict.wait(), Ok([24, 12]));

    // Invalid buffers fail through Image::wait just like rgba.
    let bad_len = cache.rgba_keyed([0x63; 32], 4, 4, vec![0u8; 4]);
    assert!(bad_len.wait().is_err());
    let bad_dim = cache.rgba_keyed([0x64; 32], crate::MAX_SIDE + 1, 1, Vec::new());
    assert!(bad_dim.wait().is_err());

    // Poisoned entries mutex still serves O(1) cache hits without panicking.
    let cache_to_poison = cache.clone();
    let poisoned = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
        let _guard = cache_to_poison.entries.lock().unwrap();
        panic!("poison ImageCache::entries");
    }));
    assert!(poisoned.is_err());
    assert!(cache.entries.lock().is_err());
    let hit_after_poison = cache.rgba_keyed(key_v1, 0, 0, NeverConvert);
    assert!(Arc::ptr_eq(after_evict.state(), hit_after_poison.state()));
}
