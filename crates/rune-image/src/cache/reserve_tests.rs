use std::sync::{Arc, mpsc};
use std::time::Duration;

use crate::pixels::{Backing, ImageAtlas};
use crate::place::{ImageFilter, SurfaceFit};
use crate::{ImageCache, ImageError, ImageId, ImageLimits, ImageSlot};

fn encode_test_png(width: u32, height: u32, rgba: [u8; 4]) -> Vec<u8> {
    crate::test_fixtures::encode_png_solid(width, height, rgba)
}

fn wait_for_wake(rx: &mpsc::Receiver<()>, label: &str) {
    assert!(
        rx.recv_timeout(Duration::from_secs(5)).is_ok(),
        "timed out waiting for wake: {label}"
    );
    while rx.try_recv().is_ok() {}
}

fn make_cache() -> (ImageCache, mpsc::Receiver<()>) {
    let (wake_tx, wake_rx) = mpsc::channel();
    let cache = ImageCache::new(Arc::new(move || {
        let _ignored = wake_tx.send(());
    }));
    (cache, wake_rx)
}

#[test]
fn reserve_keyed_fulfills_in_place_deduplicates_and_shares_load_keyed() {
    fn assert_send_sync<T: Send + Sync + 'static>() {}
    assert_send_sync::<ImageSlot>();

    let (cache, wake_rx) = make_cache();
    let png = encode_test_png(12, 8, [30, 140, 210, 255]);
    let key: ImageId = [0x11; 32];

    let (first, slot) = cache.reserve_keyed(key);
    let slot = slot.expect("initial miss returns a slot");
    assert!(slot.is_wanted());
    let mounted = first.pixels().clone();
    assert_eq!(mounted.size(), (0, 0));

    // Duplicate reservation while pending returns the same handle and no slot.
    let (pending_hit, pending_slot) = cache.reserve_keyed(key);
    assert!(pending_slot.is_none());
    assert!(Arc::ptr_eq(first.state(), pending_hit.state()));

    // load_keyed also shares the pending reservation.
    let load_hit = cache.load_keyed(key, Vec::new());
    assert!(Arc::ptr_eq(first.state(), load_hit.state()));

    // Fulfill from another thread; the already-mounted Pixels updates in place.
    let png_for_thread = png.clone();
    std::thread::spawn(move || slot.load(png_for_thread)).join().expect("fetcher thread joined");

    assert_eq!(first.wait(), Ok([12, 8]));
    assert_eq!(pending_hit.wait(), Ok([12, 8]));
    assert_eq!(mounted.size(), (12, 8));
    wait_for_wake(&wake_rx, "reserved image decoded");

    // Ready reservation hits in O(1) without returning a slot or waking.
    let (ready_hit, ready_slot) = cache.reserve_keyed(key);
    assert!(ready_slot.is_none());
    assert!(Arc::ptr_eq(first.state(), ready_hit.state()));
    assert_eq!(wake_rx.try_recv(), Err(mpsc::TryRecvError::Empty));

    // Pre-warmed load_keyed and load_keyed_with_limits satisfy reserve_keyed*.
    let pre_key: ImageId = [0x12; 32];
    let pre = cache.load_keyed(pre_key, png.clone());
    let (pre_hit, pre_slot) = cache.reserve_keyed(pre_key);
    assert!(pre_slot.is_none());
    assert!(Arc::ptr_eq(pre.state(), pre_hit.state()));

    let limits = ImageLimits::new().with_max_side(64);
    let pre_lim = cache.load_keyed_with_limits(pre_key, png, limits);
    let (lim_hit, lim_slot) = cache.reserve_keyed_with_limits(pre_key, limits);
    assert!(lim_slot.is_none());
    assert!(Arc::ptr_eq(pre_lim.state(), lim_hit.state()));
}

#[test]
fn reserve_keyed_pixels_clone_keeps_reservation_wanted_until_dropped() {
    let (cache, wake_rx) = make_cache();
    let png = encode_test_png(10, 6, [90, 180, 60, 255]);

    let (img, slot) = cache.reserve_keyed([0x21; 32]);
    let slot = slot.expect("miss returns a slot");
    let mounted = img.pixels().clone();
    drop(img);

    assert!(slot.is_wanted(), "mounted Pixels clone keeps the reservation alive");
    slot.load(png.clone());
    wait_for_wake(&wake_rx, "decode into Pixels after Image dropped");
    assert_eq!(mounted.size(), (10, 6));

    // Dropping both Image and Pixels marks the slot unwanted and skips loading.
    let (cancelled, cancelled_slot) = cache.reserve_keyed([0x22; 32]);
    let cancelled_slot = cancelled_slot.expect("miss returns a slot");
    drop(cancelled);
    assert!(!cancelled_slot.is_wanted());
    cancelled_slot.load(png);
    assert_eq!(wake_rx.try_recv(), Err(mpsc::TryRecvError::Empty));
}

#[test]
fn reserve_keyed_fail_and_drop_fail_close_evict_and_preserve_newer_entry() {
    let (cache, wake_rx) = make_cache();
    let png = encode_test_png(8, 8, [200, 100, 50, 255]);
    let key: ImageId = [0x31; 32];

    // Explicit fail resolves the pending handle, wakes, and allows an immediate retry.
    let (first, slot1) = cache.reserve_keyed(key);
    slot1.expect("first miss").fail(ImageError("upstream 503".into()));
    assert_eq!(first.wait(), Err(&ImageError("upstream 503".into())));
    wait_for_wake(&wake_rx, "explicit fail");

    let (second, slot2) = cache.reserve_keyed(key);
    let slot2 = slot2.expect("retry after fail gets a new slot");
    assert!(!Arc::ptr_eq(first.state(), second.state()));

    // Dropping an unfulfilled slot fail-closes, wakes, and allows an immediate retry.
    drop(slot2);
    assert!(second.wait().is_err());
    wait_for_wake(&wake_rx, "dropped slot");

    let (third, slot3) = cache.reserve_keyed(key);
    let slot3 = slot3.expect("retry after drop gets a new slot");
    assert!(!Arc::ptr_eq(second.state(), third.state()));

    // Evicting `third` and starting `fourth`: failing the stale `slot3` must not evict `fourth`.
    assert!(cache.evict(third.id()));
    let (fourth, slot4) = cache.reserve_keyed(key);
    let slot4 = slot4.expect("miss after evict");
    slot3.fail(ImageError("stale".into()));
    assert!(third.wait().is_err());
    wait_for_wake(&wake_rx, "stale slot fail");

    let (still_fourth, no_slot) = cache.reserve_keyed(key);
    assert!(no_slot.is_none());
    assert!(Arc::ptr_eq(fourth.state(), still_fourth.state()));

    slot4.load(png);
    assert_eq!(fourth.wait(), Ok([8, 8]));
}

#[test]
fn reserve_keyed_retries_after_decode_failure_and_enforces_max_encoded_bytes() {
    let (cache, wake_rx) = make_cache();
    let png = encode_test_png(8, 4, [15, 25, 35, 255]);
    let key: ImageId = [0x41; 32];

    let (bad, bad_slot) = cache.reserve_keyed(key);
    bad_slot.expect("miss").load(b"not a valid image".as_slice());
    assert!(bad.wait().is_err());
    wait_for_wake(&wake_rx, "failed decode");

    // Even while `bad` is still held alive, reserving again starts a fresh attempt.
    let (good, good_slot) = cache.reserve_keyed(key);
    let good_slot = good_slot.expect("retry after decode failure returns a slot");
    assert!(!Arc::ptr_eq(bad.state(), good.state()));
    good_slot.load(png.clone());
    assert_eq!(good.wait(), Ok([8, 4]));
    wait_for_wake(&wake_rx, "retry decode");

    // Explicit max_encoded_bytes rejection fails, wakes, and allows retry.
    let tight = ImageLimits::new().with_max_encoded_bytes(4);
    let (over, over_slot) = cache.reserve_keyed_with_limits([0x42; 32], tight);
    over_slot.expect("miss").load(png.clone());
    assert!(over.wait().is_err());
    wait_for_wake(&wake_rx, "oversized payload");
    let (retry, retry_slot) = cache.reserve_keyed_with_limits([0x42; 32], tight);
    assert!(retry_slot.is_some());
    assert!(!Arc::ptr_eq(over.state(), retry.state()));
    drop(retry_slot);

    // default_limits apply to reserve_keyed.
    let capped_cache = ImageCache::new(Arc::new(|| {})).with_default_limits(tight);
    let (capped, capped_slot) = capped_cache.reserve_keyed([0x43; 32]);
    capped_slot.expect("miss").load(png);
    assert!(capped.wait().is_err());
}

#[test]
fn reserve_keyed_resized_and_gpu_only_reload() {
    let (cache, wake_rx) = make_cache();
    let color = [45, 135, 215, 255];
    let png = encode_test_png(64, 32, color);
    let key: ImageId = [0x51; 32];

    let (unscaled, unscaled_slot) = cache.reserve_keyed(key);
    let (fit_img, fit_slot) = cache.reserve_keyed_resized(key, [16.0, 6.0], 2.0, SurfaceFit::Fit);
    let (fill_img, fill_slot) = cache.reserve_keyed_resized(key, [16.0, 6.0], 2.0, SurfaceFit::Fill);
    assert_ne!(unscaled.id(), fit_img.id());
    assert_ne!(fit_img.id(), fill_img.id());

    let (fit_hit, fit_hit_slot) = cache.reserve_keyed_resized(key, [16.0, 6.0], 2.0, SurfaceFit::Fit);
    assert!(fit_hit_slot.is_none());
    assert!(Arc::ptr_eq(fit_img.state(), fit_hit.state()));

    unscaled_slot.expect("unscaled slot").load(png.clone());
    fit_slot.expect("fit slot").load(png.clone());
    fill_slot.expect("fill slot").load(png.clone());

    assert_eq!(unscaled.wait(), Ok([64, 32]));
    assert_eq!(fit_img.wait(), Ok([24, 12]));
    assert_eq!(fit_img.intrinsic_size(), Some([64.0, 32.0]));
    assert_eq!(fill_img.wait(), Ok([32, 16]));
    while wake_rx.try_recv().is_ok() {}

    // gpu_only retains ReloadSpec for both unscaled and resized reservations.
    let limits = ImageLimits::new().with_mips(false).with_gpu_only(true);
    let (gpu_img, gpu_slot) = cache.reserve_keyed_with_limits([0x52; 32], limits);
    gpu_slot.expect("gpu_only slot").load(png.clone());
    assert_eq!(gpu_img.wait(), Ok([64, 32]));
    assert_eq!(gpu_img.decoded_bytes(), 64 * 32 * 4);
    while wake_rx.try_recv().is_ok() {}

    let mut atlas1 = ImageAtlas::default();
    atlas1.set_backing(Backing::Gpu);
    let (placed1, _, _) = atlas1
        .place_at_filtered_held(gpu_img.pixels(), [64.0, 32.0], None, ImageFilter::Linear)
        .expect("initial place succeeds");
    atlas1.drain_page_uploads(placed1.page, false, |_, _, _, _, _| {});
    assert_eq!(gpu_img.decoded_bytes(), 0);

    let mut atlas2 = ImageAtlas::default();
    atlas2.set_backing(Backing::Gpu);
    assert!(atlas2.place(gpu_img.pixels(), [64.0, 32.0]).is_none());
    wait_for_wake(&wake_rx, "gpu_only reload from reserved bytes");
    assert_eq!(gpu_img.decoded_bytes(), 64 * 32 * 4);

    let (gpu_resized, gpu_resized_slot) =
        cache.reserve_keyed_resized_with_limits([0x53; 32], [16.0, 8.0], 1.0, SurfaceFit::Fit, limits);
    gpu_resized_slot.expect("gpu_only resized slot").load(png);
    assert_eq!(gpu_resized.wait(), Ok([16, 8]));
    assert_eq!(gpu_resized.decoded_bytes(), 16 * 8 * 4);
    let (placed_r, _, _) = atlas1
        .place_at_filtered_held(gpu_resized.pixels(), [16.0, 8.0], None, ImageFilter::Linear)
        .expect("resized place succeeds");
    atlas1.drain_page_uploads(placed_r.page, false, |_, _, _, _, _| {});
    assert_eq!(gpu_resized.decoded_bytes(), 0);
}
