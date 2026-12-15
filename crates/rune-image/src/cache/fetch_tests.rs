use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use rune_core::diagnostic::{
    DiagnosticCode, DiagnosticSeverity, DiagnosticSubsystem, tap_diagnostics,
};

use super::{FETCHERS, FetchJob, FetchQueue};
use crate::pixels::{Backing, ImageAtlas};
use crate::place::ImageFilter;
use crate::{ImageCache, ImageError, ImageId, ImageLimits};

/// Serializes tests that intentionally hold all `FETCHERS` worker slots blocked so parallel test
/// threads cannot starve one another's barriers.
static BLOCKING_FETCH_TEST_LOCK: Mutex<()> = Mutex::new(());

struct ReleaseOnDrop(Vec<mpsc::Sender<()>>);

impl ReleaseOnDrop {
    fn release(&mut self) {
        for tx in self.0.drain(..) {
            let _ignored = tx.send(());
        }
    }
}

impl Drop for ReleaseOnDrop {
    fn drop(&mut self) {
        self.release();
    }
}

fn encode_test_png(width: u32, height: u32, rgba: [u8; 4]) -> Vec<u8> {
    let mut out = Vec::new();
    let img = image::RgbaImage::from_pixel(width, height, image::Rgba(rgba));
    img.write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png).unwrap();
    out
}

fn scoped_key(account: &str, asset: &str) -> ImageId {
    let mut hash = rune_core::blake3::Hasher::new();
    hash.update(account.as_bytes());
    hash.update(&[0]);
    hash.update(asset.as_bytes());
    *hash.finalize().as_bytes()
}

fn wait_for_wake(rx: &mpsc::Receiver<()>, label: &str) {
    assert!(
        rx.recv_timeout(Duration::from_secs(5)).is_ok(),
        "timed out waiting for wake: {label}"
    );
    while rx.try_recv().is_ok() {}
}

#[test]
fn fetch_keyed_deduplicates_inflight_and_ready_shares_load_keyed_and_scopes_accounts() {
    let (wake_tx, wake_rx) = mpsc::channel();
    let cache = ImageCache::new(Arc::new(move || {
        let _ignored = wake_tx.send(());
    }));

    let png = encode_test_png(12, 8, [30, 140, 210, 255]);
    let key = scoped_key("acct-alpha", "https://cdn.example/avatar.png");

    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let mut guard = ReleaseOnDrop(vec![release_tx]);
    let calls = Arc::new(AtomicUsize::new(0));

    let calls_for_fetch = Arc::clone(&calls);
    let png_for_fetch = png.clone();
    let first = cache.fetch_keyed(key, move |_| {
        calls_for_fetch.fetch_add(1, Ordering::SeqCst);
        let _ignored = entered_tx.send(());
        let _ignored = release_rx.recv_timeout(Duration::from_secs(5));
        Ok(Arc::from(png_for_fetch))
    });

    assert!(entered_rx.recv_timeout(Duration::from_secs(5)).is_ok());

    // In-flight deduplication: a second call with the same key returns the same handle without
    // invoking its fetcher.
    let inflight_hit = cache.fetch_keyed(key, |_| {
        panic!("fetcher must not run on an in-flight cache hit");
    });
    assert!(Arc::ptr_eq(first.state(), inflight_hit.state()));
    assert_eq!(first.id(), inflight_hit.id());

    guard.release();
    assert_eq!(first.wait(), Ok([12, 8]));
    assert_eq!(inflight_hit.wait(), Ok([12, 8]));
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    wait_for_wake(&wake_rx, "initial fetch completion");

    // Ready deduplication: hits in O(1) without calling fetcher or re-waking.
    let ready_hit = cache.fetch_keyed(key, |_| {
        panic!("fetcher must not run on a ready cache hit");
    });
    assert!(Arc::ptr_eq(first.state(), ready_hit.state()));
    assert_eq!(wake_rx.try_recv(), Err(mpsc::TryRecvError::Empty));

    // Pre-warmed load_keyed shares the exact unscaled entry with fetch_keyed.
    let pre_key = scoped_key("acct-alpha", "https://cdn.example/prewarmed.png");
    let prewarmed = cache.load_keyed(pre_key, png.clone());
    let shared_fetch = cache.fetch_keyed(pre_key, |_| {
        panic!("pre-warmed load_keyed entry must satisfy fetch_keyed in O(1)");
    });
    assert!(Arc::ptr_eq(prewarmed.state(), shared_fetch.state()));
    assert_eq!(prewarmed.id(), shared_fetch.id());
    assert_eq!(shared_fetch.wait(), Ok([12, 8]));

    // load_keyed_with_limits and fetch_keyed_with_limits share identical non-default limits.
    let custom_limits = ImageLimits::new().with_max_side(64);
    let pre_limited = cache.load_keyed_with_limits(pre_key, png.clone(), custom_limits);
    let fetch_limited = cache.fetch_keyed_with_limits(pre_key, custom_limits, |_| {
        panic!("pre-warmed load_keyed_with_limits must satisfy fetch_keyed_with_limits");
    });
    assert!(Arc::ptr_eq(pre_limited.state(), fetch_limited.state()));
    assert_eq!(fetch_limited.wait(), Ok([12, 8]));

    // Account scoping: a distinct account key for the same URL resolves independently.
    let other_account_key = scoped_key("acct-beta", "https://cdn.example/avatar.png");
    let png_beta = encode_test_png(6, 4, [220, 60, 40, 255]);
    let beta_img = cache.fetch_keyed(other_account_key, move |_| Ok(Arc::from(png_beta)));
    assert_ne!(first.id(), beta_img.id());
    assert!(!Arc::ptr_eq(first.state(), beta_img.state()));
    assert_eq!(beta_img.wait(), Ok([6, 4]));

    // Scaled keyed fetch is domain-separated from unscaled and downsamples cleanly.
    let wide_png = encode_test_png(32, 16, [50, 200, 90, 255]);
    let scaled_key = scoped_key("acct-alpha", "https://cdn.example/wide.png");
    let unscaled = cache.fetch_keyed(scaled_key, {
        let wide_png = wide_png.clone();
        move |_| Ok(Arc::from(wide_png))
    });
    let scaled = cache.fetch_keyed_scaled(scaled_key, 8.0, 1.0, move |_| Ok(Arc::from(wide_png)));
    assert_ne!(unscaled.id(), scaled.id());
    assert_eq!(unscaled.wait(), Ok([32, 16]));
    assert_eq!(scaled.wait(), Ok([8, 4]));
    assert_eq!(scaled.intrinsic_size(), Some([8.0, 4.0]));
}

#[test]
fn fetch_keyed_enforces_max_encoded_bytes_and_wakes_on_rejection() {
    let (wake_tx, wake_rx) = mpsc::channel();
    let cache = ImageCache::new(Arc::new(move || {
        let _ignored = wake_tx.send(());
    }));

    let limits = ImageLimits::new().with_max_encoded_bytes(128);
    let (seen_tx, seen_rx) = mpsc::channel();
    let over = cache.fetch_keyed_with_limits([0xA1; 32], limits, move |max_bytes| {
        let _ignored = seen_tx.send(max_bytes);
        Ok(Arc::from(vec![0u8; 129]))
    });
    assert_eq!(seen_rx.recv_timeout(Duration::from_secs(5)), Ok(128));
    let err = over.wait().expect_err("129-byte payload must be rejected at 128-byte cap");
    assert!(err.0.contains("129") && err.0.contains("128"), "unexpected error: {}", err.0);
    wait_for_wake(&wake_rx, "max_encoded_bytes rejection");

    // Scaled fetch also passes max_bytes and rejects oversized payloads with a wake.
    let (scaled_seen_tx, scaled_seen_rx) = mpsc::channel();
    let over_scaled =
        cache.fetch_keyed_scaled_with_limits([0xA2; 32], 16.0, 1.0, limits, move |max_bytes| {
            let _ignored = scaled_seen_tx.send(max_bytes);
            Ok(Arc::from(vec![0u8; 129]))
        });
    assert_eq!(scaled_seen_rx.recv_timeout(Duration::from_secs(5)), Ok(128));
    assert!(over_scaled.wait().is_err());
    wait_for_wake(&wake_rx, "scaled max_encoded_bytes rejection");

    // Exact byte budget succeeds while budget - 1 rejects.
    let tiny_png = encode_test_png(1, 1, [10, 20, 30, 255]);
    assert!(tiny_png.len() <= 128, "1x1 PNG should fit within 128 bytes");
    let exact = ImageLimits::new().with_max_encoded_bytes(tiny_png.len() as u64);
    let too_tight = ImageLimits::new().with_max_encoded_bytes((tiny_png.len() - 1) as u64);

    let ok_img = cache.fetch_keyed_with_limits([0xA3; 32], exact, {
        let tiny_png = tiny_png.clone();
        move |max_bytes| {
            assert_eq!(max_bytes, tiny_png.len());
            Ok(Arc::from(tiny_png))
        }
    });
    assert_eq!(ok_img.wait(), Ok([1, 1]));

    let tight_img = cache.fetch_keyed_with_limits([0xA3; 32], too_tight, move |_| {
        Ok(Arc::from(tiny_png))
    });
    assert_ne!(ok_img.id(), tight_img.id());
    assert!(tight_img.wait().is_err());
}

#[test]
fn fetch_keyed_failure_evict_and_clean_retry() {
    let (wake_tx, wake_rx) = mpsc::channel();
    let cache = ImageCache::new(Arc::new(move || {
        let _ignored = wake_tx.send(());
    }));
    let key: ImageId = [0xB1; 32];

    let failed = cache.fetch_keyed(key, |_| Err(ImageError("upstream 503".into())));
    assert_eq!(failed.wait(), Err(&ImageError("upstream 503".into())));
    wait_for_wake(&wake_rx, "failed fetch completion");

    // While the failed handle stays alive, another request hits the cached error.
    let still_cached = cache.fetch_keyed(key, |_| {
        panic!("cached error handle should still deduplicate before evict");
    });
    assert!(Arc::ptr_eq(failed.state(), still_cached.state()));

    // Evicting by ImageId removes the live entry and allows a clean retry.
    assert!(cache.evict(failed.id()));
    assert!(!cache.evict(failed.id()));
    assert!(!cache.evict([0xFE; 32]));

    let png = encode_test_png(8, 8, [90, 180, 250, 255]);
    let retried = cache.fetch_keyed(key, move |_| Ok(Arc::from(png)));
    assert!(!Arc::ptr_eq(failed.state(), retried.state()));
    assert_eq!(retried.wait(), Ok([8, 8]));
    wait_for_wake(&wake_rx, "retried fetch completion");

    // Existing failed handle remains intact.
    assert_eq!(failed.wait(), Err(&ImageError("upstream 503".into())));
}

#[test]
fn fetch_keyed_panicking_fetcher_resolves_err_without_poisoning_pool() {
    let (wake_tx, wake_rx) = mpsc::channel();
    let cache = ImageCache::new(Arc::new(move || {
        let _ignored = wake_tx.send(());
    }));

    let marker = "fetch-panic-sentinel-7805";
    let seen = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&seen);
    let _diag_guard = tap_diagnostics(move |diag| {
        if diag.code() == DiagnosticCode::ImageDecodePanic && diag.message().contains(marker) {
            rune_core::sync::lock_unpoisoned(&sink).push(diag.clone());
        }
    });

    let panicked = cache.fetch_keyed([0xC1; 32], move |_| -> Result<Arc<[u8]>, ImageError> {
        panic!("{marker}");
    });
    let err = panicked.wait().expect_err("panicking fetcher must resolve to Err");
    assert!(err.0.contains(marker), "unexpected panic error: {}", err.0);
    wait_for_wake(&wake_rx, "panicking fetch completion");

    let list = rune_core::sync::lock_unpoisoned(&seen);
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].subsystem(), DiagnosticSubsystem::Image);
    assert_eq!(list[0].severity(), DiagnosticSeverity::Error);
    assert_eq!(list[0].code(), DiagnosticCode::ImageDecodePanic);
    drop(list);

    // Subsequent fetch on the same pool succeeds without poisoning.
    let png = encode_test_png(4, 4, [255, 200, 0, 255]);
    let healthy = cache.fetch_keyed([0xC2; 32], move |_| Ok(Arc::from(png)));
    assert_eq!(healthy.wait(), Ok([4, 4]));
}

#[test]
fn fetch_keyed_dropped_handle_cancels_before_running_fetcher() {
    let _serial = BLOCKING_FETCH_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let cache = ImageCache::new(Arc::new(|| {}));
    let png = encode_test_png(4, 4, [15, 30, 45, 255]);

    let (entered_tx, entered_rx) = mpsc::channel();
    let mut release_txs = Vec::with_capacity(FETCHERS);
    let mut blockers = Vec::with_capacity(FETCHERS);
    for i in 0..FETCHERS {
        let (rel_tx, rel_rx) = mpsc::channel();
        release_txs.push(rel_tx);
        let ent = entered_tx.clone();
        let bytes = png.clone();
        blockers.push(cache.fetch_keyed([0xD0 + i as u8; 32], move |_| {
            let _ignored = ent.send(());
            let _ignored = rel_rx.recv_timeout(Duration::from_secs(5));
            Ok(Arc::from(bytes))
        }));
    }
    let mut guard = ReleaseOnDrop(release_txs);
    for _ in 0..FETCHERS {
        assert!(entered_rx.recv_timeout(Duration::from_secs(5)).is_ok());
    }

    // All FETCHERS workers are occupied, so this request sits in FETCHING.pending until dropped.
    let calls = Arc::new(AtomicUsize::new(0));
    let calls_for_fetch = Arc::clone(&calls);
    let cancelled = cache.fetch_keyed([0xDF; 32], move |_| {
        calls_for_fetch.fetch_add(1, Ordering::SeqCst);
        Ok(Arc::from(encode_test_png(4, 4, [0, 0, 0, 255])))
    });
    drop(cancelled);

    let sentinel = cache.fetch_keyed([0xDE; 32], move |_| Ok(Arc::from(png)));
    guard.release();

    for img in blockers {
        assert_eq!(img.wait(), Ok([4, 4]));
    }
    assert_eq!(sentinel.wait(), Ok([4, 4]));
    assert_eq!(calls.load(Ordering::SeqCst), 0, "dropped handle must never invoke its fetcher");
}

#[test]
fn four_blocked_fetchers_do_not_block_local_decoding_workers() {
    let _serial = BLOCKING_FETCH_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let cache = ImageCache::new(Arc::new(|| {}));
    let fetch_png = encode_test_png(4, 4, [100, 100, 100, 255]);
    let local_png = encode_test_png(16, 12, [20, 200, 140, 255]);

    let (entered_tx, entered_rx) = mpsc::channel();
    let released = Arc::new(AtomicBool::new(false));
    let any_exited = Arc::new(AtomicBool::new(false));
    let mut release_txs = Vec::with_capacity(FETCHERS);
    let mut blockers = Vec::with_capacity(FETCHERS);
    for i in 0..FETCHERS {
        let (rel_tx, rel_rx) = mpsc::channel();
        release_txs.push(rel_tx);
        let ent = entered_tx.clone();
        let bytes = fetch_png.clone();
        let released_ref = Arc::clone(&released);
        let exited_ref = Arc::clone(&any_exited);
        blockers.push(cache.fetch_keyed([0xE0 + i as u8; 32], move |_| {
            let _ignored = ent.send(());
            assert!(
                rel_rx.recv_timeout(Duration::from_secs(5)).is_ok(),
                "blocked fetcher timed out before release barrier"
            );
            assert!(
                released_ref.load(Ordering::SeqCst),
                "fetcher unblocked before local decode finished"
            );
            exited_ref.store(true, Ordering::SeqCst);
            Ok(Arc::from(bytes))
        }));
    }
    let mut guard = ReleaseOnDrop(release_txs);
    for _ in 0..FETCHERS {
        assert!(entered_rx.recv_timeout(Duration::from_secs(5)).is_ok());
    }
    assert!(!any_exited.load(Ordering::SeqCst));

    // While all 4 fetch workers are still parked, local DECODING completes promptly.
    let local = cache.load(local_png);
    assert_eq!(local.wait(), Ok([16, 12]));
    assert!(
        !any_exited.load(Ordering::SeqCst),
        "local decode must complete while all 4 fetchers remain parked"
    );

    released.store(true, Ordering::SeqCst);
    guard.release();
    for img in blockers {
        assert_eq!(img.wait(), Ok([4, 4]));
    }
    assert!(any_exited.load(Ordering::SeqCst));
}

#[test]
fn fetch_keyed_with_gpu_only_populates_reload_spec_and_redecodes_from_bytes() {
    let (wake_tx, wake_rx) = mpsc::channel();
    let cache = ImageCache::new(Arc::new(move || {
        let _ignored = wake_tx.send(());
    }));
    let color = [45, 135, 215, 255];
    let png = encode_test_png(32, 16, color);
    let limits = ImageLimits::new().with_mips(false).with_gpu_only(true);
    let fetch_calls = Arc::new(AtomicUsize::new(0));

    let calls_ref = Arc::clone(&fetch_calls);
    let png_for_unscaled = png.clone();
    let img = cache.fetch_keyed_with_limits([0xF1; 32], limits, move |_| {
        calls_ref.fetch_add(1, Ordering::SeqCst);
        Ok(Arc::from(png_for_unscaled))
    });
    assert_eq!(img.wait(), Ok([32, 16]));
    assert_eq!(img.decoded_bytes(), 32 * 16 * 4);
    while wake_rx.try_recv().is_ok() {}

    // GPU upload releases CPU pixels because ReloadSpec was populated before decode_later.
    let mut atlas1 = ImageAtlas::default();
    atlas1.set_backing(Backing::Gpu);
    let (placed1, _, _) = atlas1
        .place_at_filtered_held(img.pixels(), [32.0, 16.0], None, ImageFilter::Linear)
        .expect("initial place succeeds");
    atlas1.drain_page_uploads(placed1.page, false, |_, _, _, _, _| {});
    assert_eq!(img.decoded_bytes(), 0);
    assert!(img.to_rgba().is_none());

    // A second GPU atlas triggers async reload from the retained ReloadSpec without re-fetching.
    let mut atlas2 = ImageAtlas::default();
    atlas2.set_backing(Backing::Gpu);
    assert!(atlas2.place(img.pixels(), [32.0, 16.0]).is_none());
    wait_for_wake(&wake_rx, "gpu_only reload from fetched bytes");
    assert_eq!(img.decoded_bytes(), 32 * 16 * 4);
    assert_eq!(fetch_calls.load(Ordering::SeqCst), 1);

    let placed2 = atlas2.place(img.pixels(), [32.0, 16.0]).expect("place after reload succeeds");
    let mut reloaded_pixel = None;
    atlas2.drain_page_uploads(placed2.page, false, |_, _, _, _, bytes| {
        reloaded_pixel = Some([bytes[0], bytes[1], bytes[2], bytes[3]]);
    });
    assert_eq!(reloaded_pixel, Some(color));
    assert_eq!(img.decoded_bytes(), 0);

    // Scaled gpu_only fetch also populates ReloadSpec and drops CPU bytes after upload.
    let scaled = cache.fetch_keyed_scaled_with_limits([0xF2; 32], 16.0, 1.0, limits, move |_| {
        Ok(Arc::from(png))
    });
    assert_eq!(scaled.wait(), Ok([16, 8]));
    assert_eq!(scaled.decoded_bytes(), 16 * 8 * 4);
    let mut atlas3 = ImageAtlas::default();
    atlas3.set_backing(Backing::Gpu);
    let (placed3, _, _) = atlas3
        .place_at_filtered_held(scaled.pixels(), [16.0, 8.0], None, ImageFilter::Linear)
        .expect("scaled place succeeds");
    atlas3.drain_page_uploads(placed3.page, false, |_, _, _, _, _| {});
    assert_eq!(scaled.decoded_bytes(), 0);
}

#[test]
fn fetch_queue_aging_uses_immutable_enqueued_seq_even_when_touched() {
    let mut queue = FetchQueue::new();
    let waker: rune_core::Waker = Arc::new(|| {});
    let mut states = Vec::with_capacity(10);
    for i in 0..10u8 {
        let state = Arc::new(crate::State::new([i; 32], crate::Pixels::new()));
        queue.push(FetchJob {
            state: Arc::downgrade(&state),
            fetcher: Box::new(|_| Err(ImageError("unused".into()))),
            max_px: None,
            limits: ImageLimits::new(),
            waker: Arc::clone(&waker),
            enqueued_seq: 0,
        });
        states.push(state);
    }

    let mut dead = Vec::new();
    let mut retired = Vec::new();
    // First 7 pops take LIFO order: 9, 8, 7, 6, 5, 4, 3; leaving 0, 1, 2.
    for expected in (3..10u8).rev() {
        let job = queue.pop_next(&mut dead, &mut retired).expect("expected LIFO job");
        let strong = job.state.upgrade().expect("state alive");
        assert!(Arc::ptr_eq(&strong, &states[expected as usize]));
        retired.clear();
    }

    // Refreshing request_seq on the oldest entry (0) must NOT prevent it from winning the 8th
    // anti-starvation pop (which compares immutable enqueued_seq).
    states[0].touch_request_seq();
    let aged = queue.pop_next(&mut dead, &mut retired).expect("expected 8th aging pop");
    let strong = aged.state.upgrade().expect("state alive");
    assert!(Arc::ptr_eq(&strong, &states[0]), "8th pop must select smallest enqueued_seq");
}

#[test]
fn fetch_keyed_cancelled_closure_drop_panic_does_not_strand_live_job() {
    struct PanicOnUnusedDrop {
        armed: bool,
    }
    impl Drop for PanicOnUnusedDrop {
        fn drop(&mut self) {
            if self.armed {
                panic!("cancelled-closure-drop-panic-7827");
            }
        }
    }

    let _serial = BLOCKING_FETCH_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let cache = ImageCache::new(Arc::new(|| {}));
    let png = encode_test_png(4, 4, [70, 90, 110, 255]);

    let (entered_tx, entered_rx) = mpsc::channel();
    let mut release_txs = Vec::with_capacity(FETCHERS);
    let mut blockers = Vec::with_capacity(FETCHERS);
    for i in 0..FETCHERS {
        let (rel_tx, rel_rx) = mpsc::channel();
        release_txs.push(rel_tx);
        let ent = entered_tx.clone();
        let bytes = png.clone();
        blockers.push(cache.fetch_keyed([0x90 + i as u8; 32], move |_| {
            let _ignored = ent.send(());
            let _ignored = rel_rx.recv_timeout(Duration::from_secs(5));
            Ok(Arc::from(bytes))
        }));
    }
    let mut guard = ReleaseOnDrop(release_txs);
    for _ in 0..FETCHERS {
        assert!(entered_rx.recv_timeout(Duration::from_secs(5)).is_ok());
    }

    // Enqueue a cancelled job whose Drop panics alongside a live job while all 4 workers are full.
    let trap = PanicOnUnusedDrop { armed: true };
    let cancelled = cache.fetch_keyed([0x9A; 32], move |_| {
        let mut trap = trap;
        trap.armed = false;
        Ok(Arc::from(Vec::new()))
    });
    let live = cache.fetch_keyed([0x9B; 32], move |_| Ok(Arc::from(png)));
    drop(cancelled);

    guard.release();
    for img in blockers {
        assert_eq!(img.wait(), Ok([4, 4]));
    }
    assert_eq!(live.wait(), Ok([4, 4]));
}

#[test]
fn evict_removes_aliased_entries_for_same_state() {
    let cache = ImageCache::new(Arc::new(|| {}));
    let png = encode_test_png(4, 4, [12, 34, 56, 255]);
    let img = cache.load_keyed([0x77; 32], png);
    assert_eq!(img.wait(), Ok([4, 4]));

    let alias_id: ImageId = [0x78; 32];
    {
        let mut entries = cache.entries.lock().unwrap_or_else(|e| e.into_inner());
        entries.insert(alias_id, Arc::downgrade(img.state()));
        assert!(entries.get(&img.id()).is_some());
        assert!(entries.get(&alias_id).is_some());
    }

    assert!(cache.evict(img.id()));
    let entries = cache.entries.lock().unwrap_or_else(|e| e.into_inner());
    assert!(entries.get(&img.id()).is_none());
    assert!(entries.get(&alias_id).is_none(), "evict must also remove aliased keys for the same State");
}

#[test]
fn evict_before_ktx2_alias_registration_prevents_reentry() {
    let cache = ImageCache::new(Arc::new(|| {}));
    let png = encode_test_png(4, 4, [12, 34, 56, 255]);
    let evicted = cache.load_keyed([0x79; 32], png.clone());
    assert_eq!(evicted.wait(), Ok([4, 4]));

    let path = std::path::Path::new("evicted-alias.ktx2");
    let header = crate::ktx2::Ktx2FileHeader { width: 64, height: 64, level_count: 3 };
    let level_id = super::super::load::file_scaled_level_id(path, 1, None);

    // Evict before an in-flight worker tries to register its canonical KTX2 level alias.
    assert!(cache.evict(evicted.id()));
    {
        let mut entries = cache.entries.lock().unwrap_or_else(|e| e.into_inner());
        let followed = entries.claim_or_follow_ktx2_level(path, None, header, 1, evicted.state());
        assert!(followed.is_none());
        assert!(
            entries.get(&level_id).is_none(),
            "evicted State must not re-enter CacheEntries under its KTX2 level_id alias"
        );
        assert!(
            entries.lookup_live_ktx2_header(path).is_none(),
            "evicted State must not register a live KTX2 header entry"
        );
    }

    // Even after a replacement State occupies the same primary id, the evicted State still cannot
    // register under level_id, whereas the live replacement can.
    let replacement = cache.load_keyed([0x79; 32], png);
    assert_eq!(replacement.wait(), Ok([4, 4]));
    assert!(!Arc::ptr_eq(evicted.state(), replacement.state()));
    {
        let mut entries = cache.entries.lock().unwrap_or_else(|e| e.into_inner());
        assert!(entries.claim_or_follow_ktx2_level(path, None, header, 1, evicted.state()).is_none());
        assert!(entries.get(&level_id).is_none());

        assert!(entries.claim_or_follow_ktx2_level(path, None, header, 1, replacement.state()).is_none());
        let registered = entries.get(&level_id).and_then(std::sync::Weak::upgrade);
        assert!(registered.as_ref().is_some_and(|s| Arc::ptr_eq(s, replacement.state())));
    }
}
