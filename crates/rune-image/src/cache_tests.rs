use super::*;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

#[test]
fn request_set_recovers_from_poisoned_entries_and_runs_waker_unlocked() {
    let slot: Arc<OnceLock<Arc<ImageCache>>> = Arc::new(OnceLock::new());
    let slot_for_waker = slot.clone();
    let unlocked_in_waker = Arc::new(AtomicBool::new(false));
    let unlocked_flag = unlocked_in_waker.clone();
    let wakes = Arc::new(AtomicUsize::new(0));
    let wakes_for_waker = wakes.clone();

    let cache = Arc::new(ImageCache::new(Arc::new(move || {
        let count = wakes_for_waker.fetch_add(1, Ordering::SeqCst) + 1;
        if count == 1
            && let Some(cache) = slot_for_waker.get()
        {
            if !matches!(cache.entries.try_lock(), Err(std::sync::TryLockError::WouldBlock)) {
                unlocked_flag.store(true, Ordering::SeqCst);
            }
            let nested = cache.rgba(1, 1, vec![1, 2, 3, 255]);
            assert_eq!(nested.size(), Some([1, 1]));
        }
    })));
    assert!(slot.set(cache.clone()).is_ok());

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