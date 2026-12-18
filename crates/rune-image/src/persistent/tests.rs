use core::time::Duration;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use super::{
    CacheControl, CachedMeta, HEADER_BYTES, PersistentCache, PersistentCacheConfig,
    PersistentCacheError, cache_key, cache_key_scoped, key_to_hex, now_unix_secs,
};

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("rune-image-pers-{tag}-{}-{id}", std::process::id()));
        fs::remove_dir_all(&dir).ok();
        fs::create_dir_all(&dir).expect("create temp dir");
        Self(dir)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).ok();
    }
}

fn assert_send_sync<T: Send + Sync>() {}

#[test]
fn keys_namespaces_and_cache_control() {
    assert_send_sync::<PersistentCache>();
    let k1 = cache_key("https://example.com/a.png");
    let k2 = cache_key("https://example.com/b.png");
    assert_ne!(k1, k2);
    assert_eq!(cache_key("https://example.com/a.png"), k1);
    assert_ne!(cache_key_scoped("u1", "a/b"), cache_key_scoped("u1a", "/b"));
    assert_eq!(key_to_hex(k1).len(), 64);

    for bad in ["", ".", "..", "a/b", "a\\b", "a..b", "a:b", "a b"] {
        assert_eq!(
            PersistentCache::open(bad, "ns", PersistentCacheConfig::new()).unwrap_err(),
            PersistentCacheError::InvalidNamespace,
            "app_id {bad:?} must be rejected"
        );
        assert_eq!(
            PersistentCache::open("app", bad, PersistentCacheConfig::new()).unwrap_err(),
            PersistentCacheError::InvalidNamespace,
            "namespace {bad:?} must be rejected"
        );
    }
    let long = "a".repeat(65);
    assert_eq!(
        PersistentCache::open("app", &long, PersistentCacheConfig::new()).unwrap_err(),
        PersistentCacheError::InvalidNamespace
    );

    let cc = CacheControl::parse("public, MAX-AGE=\"300\", must-revalidate");
    assert_eq!(cc.max_age_secs, Some(300));
    assert!(cc.must_revalidate && !cc.no_store && !cc.no_cache);
    assert!(
        CachedMeta::from_headers(None, None, Some("no-store, max-age=60"), None, None).is_none()
    );
    let nc = CachedMeta::from_headers(Some("\"v1\""), None, Some("no-cache"), None, None).unwrap();
    assert!(!nc.is_fresh_at(now_unix_secs()));
    let ttl =
        CachedMeta::from_headers(None, None, None, None, Some(Duration::from_secs(120))).unwrap();
    assert!(ttl.is_fresh_at(now_unix_secs()));
}

#[test]
fn disk_hit_miss_overwrite_reopen_and_eviction() {
    let dir = TempDir::new("basic");
    let cfg = PersistentCacheConfig::new()
        .with_max_bytes(20)
        .with_max_entries(2)
        .with_max_entry_bytes(10)
        .with_sync_writes(true);
    let cache = PersistentCache::open_dir(&dir.0, cfg).unwrap();

    let ka = cache_key("a");
    let kb = cache_key("b");
    let kc = cache_key("c");
    assert!(cache.get(ka).is_none());
    assert_eq!(cache.stats().misses, 1);

    let meta_a = CachedMeta::from_headers(
        Some("\"ea\""),
        Some("Wed, 01 Jan 2026 00:00:00 GMT"),
        Some("max-age=3600"),
        Some("image/png"),
        None,
    )
    .unwrap();
    assert!(cache.put(ka, b"12345678", meta_a.clone()).unwrap());
    let hit = cache.get(ka).unwrap();
    assert_eq!(&*hit.bytes, b"12345678");
    assert_eq!(hit.meta.etag.as_deref(), Some("\"ea\""));
    assert_eq!(hit.meta.content_type.as_deref(), Some("image/png"));

    // Overwrite atomically updates bytes and occupancy.
    assert!(cache.put(ka, b"1234567890", meta_a).unwrap());
    assert_eq!(&*cache.get(ka).unwrap().bytes, b"1234567890");
    assert_eq!(cache.stats().bytes, 10);

    // Oversized entry is rejected cleanly without disturbing existing entries.
    assert!(matches!(
        cache.put(kb, b"01234567890", CachedMeta::default()),
        Err(PersistentCacheError::EntryTooLarge {
            bytes: 11,
            limit: 10
        })
    ));

    // Insert kb (8B -> 18B), touch ka so kb is LRU, then insert kc (8B -> 26B > 20B) -> evicts kb.
    assert!(cache.put(kb, b"bbbbbbbb", CachedMeta::default()).unwrap());
    assert!(cache.get(ka).is_some());
    assert!(cache.put(kc, b"cccccccc", CachedMeta::default()).unwrap());
    assert!(cache.get(kb).is_none(), "kb should be evicted as LRU");
    assert!(cache.get(ka).is_some());
    assert!(cache.get(kc).is_some());
    assert!(cache.stats().bytes <= 20 && cache.stats().evictions >= 1);

    // Reopen across restarts preserves verified entries and cleans only stale .tmp files.
    let stale_tmp = dir.0.join(&key_to_hex(ka)[..2]).join("stale.1.2.tmp");
    fs::write(&stale_tmp, b"partial").unwrap();
    fs::OpenOptions::new()
        .write(true)
        .open(&stale_tmp)
        .unwrap()
        .set_modified(rune_core::time::system_now() - Duration::from_secs(120))
        .unwrap();
    drop(cache);
    let reopened = PersistentCache::open_dir(&dir.0, cfg).unwrap();
    assert_eq!(&*reopened.get(ka).unwrap().bytes, b"1234567890");
    assert!(!stale_tmp.exists(), "stale .tmp must be cleaned on scan");

    // max_entries=2 evicts oldest even when bytes fit within max_bytes.
    let kd = cache_key("d");
    assert!(reopened.put(kd, b"d", CachedMeta::default()).unwrap());
    assert_eq!(reopened.stats().entries, 2);

    // touch_meta refreshes ETag and expires_at without altering payload; no-store removes it.
    assert!(
        reopened
            .touch_meta(ka, Some("\"ea2\""), None, Some("max-age=600"))
            .unwrap()
    );
    assert_eq!(
        reopened.get(ka).unwrap().meta.etag.as_deref(),
        Some("\"ea2\"")
    );
    assert!(
        !reopened
            .touch_meta(ka, None, None, Some("no-store"))
            .unwrap()
    );
    assert!(reopened.get(ka).is_none());

    assert!(reopened.remove(kd));
    assert!(!reopened.remove(kd));
    reopened.clear().unwrap();
    assert_eq!(reopened.stats().entries, 0);
}

#[test]
fn disk_corruption_recovery_and_zero_capacity() {
    let dir = TempDir::new("corrupt");
    let cfg = PersistentCacheConfig::new();
    let cache = PersistentCache::open_dir(&dir.0, cfg).unwrap();
    let k = cache_key("https://example.com/corrupt.png");
    cache.put(k, b"hello world", CachedMeta::default()).unwrap();

    let hex = key_to_hex(k);
    let path = dir.0.join(&hex[..2]).join(format!("{}.rnic", &hex[2..]));
    let mut raw = fs::read(&path).unwrap();
    assert!(raw.len() > HEADER_BYTES);
    let last = raw.len() - 1;
    raw[last] ^= 0xFF;
    fs::write(&path, &raw).unwrap();
    assert!(cache.get(k).is_none());
    assert!(!path.exists(), "corrupt file must be unlinked");
    assert_eq!(cache.stats().corruptions, 1);

    // Truncated entry placed directly on disk is purged during scan.
    let bad_path = dir.0.join(&hex[..2]).join(format!("{}.rnic", &hex[2..]));
    fs::write(&bad_path, b"RNICACH1short").unwrap();
    drop(cache);
    let reopened = PersistentCache::open_dir(&dir.0, cfg).unwrap();
    assert!(reopened.get(k).is_none());
    assert!(!bad_path.exists());
    assert_eq!(reopened.stats().corruptions, 1);

    // Wrong-key file (copying k2's valid envelope under k's filename) is rejected and deleted.
    let k2 = cache_key("https://example.com/other.png");
    reopened.put(k2, b"other", CachedMeta::default()).unwrap();
    let hex2 = key_to_hex(k2);
    let valid_other =
        fs::read(dir.0.join(&hex2[..2]).join(format!("{}.rnic", &hex2[2..]))).unwrap();
    fs::create_dir_all(dir.0.join(&hex[..2])).unwrap();
    fs::write(&path, &valid_other).unwrap();
    drop(reopened);
    let reopened2 = PersistentCache::open_dir(&dir.0, cfg).unwrap();
    assert!(reopened2.get(k).is_none());
    assert!(!path.exists());
    assert_eq!(reopened2.get(k2).unwrap().bytes.as_ref(), b"other");

    let zero =
        PersistentCache::open_dir(&dir.0, PersistentCacheConfig::new().with_max_bytes(0)).unwrap();
    assert!(!zero.put(k, b"abc", CachedMeta::default()).unwrap());
    assert!(zero.get(k).is_none());

    let file_root = dir.0.join("not-a-dir");
    fs::write(&file_root, b"x").unwrap();
    assert!(matches!(
        PersistentCache::open_dir(&file_root, PersistentCacheConfig::new()),
        Err(PersistentCacheError::Unavailable(_))
    ));
}

#[cfg(all(feature = "runtime", feature = "png"))]
#[test]
fn image_cache_fetch_persistent_hit_and_stale_while_revalidate() {
    use std::sync::Arc;
    use std::sync::atomic::AtomicUsize;

    use crate::{FetchResponse, ImageCache, encode_png_rgba8};

    let dir = TempDir::new("imgcache");
    let pers = PersistentCache::open_dir(&dir.0, PersistentCacheConfig::new()).unwrap();
    let png1: Arc<[u8]> = encode_png_rgba8(1, 1, &[255, 0, 0, 255]).unwrap().into();
    let green2x2 = [0u8, 255, 0, 255].repeat(4);
    let png2: Arc<[u8]> = encode_png_rgba8(2, 2, &green2x2).unwrap().into();
    let key = cache_key("https://example.com/avatar.png");

    // 1. Cold miss fetches and writes to disk.
    let calls = Arc::new(AtomicUsize::new(0));
    let ic1 = ImageCache::new(Arc::new(|| {})).with_persistent_cache(pers.clone());
    let c1 = Arc::clone(&calls);
    let p1 = Arc::clone(&png1);
    let img1 = ic1.fetch_persistent(key, move |req| {
        assert!(req.etag.is_none());
        c1.fetch_add(1, Ordering::SeqCst);
        Ok(FetchResponse::Fresh {
            bytes: p1,
            etag: Some("\"v1\"".into()),
            last_modified: None,
            cache_control: Some("max-age=3600".into()),
            content_type: Some("image/png".into()),
        })
    });
    assert_eq!(img1.wait(), Ok([1, 1]));
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    // 2. Fresh hit on a brand-new ImageCache skips the fetcher completely.
    let ic2 = ImageCache::new(Arc::new(|| {})).with_persistent_cache(pers.clone());
    let img2 = ic2.fetch_persistent(key, |_| panic!("fresh disk hit must not invoke fetcher"));
    assert_eq!(img2.wait(), Ok([1, 1]));

    // 3. Stale entry with 304 Not Modified keeps pixels and refreshes ETag/TTL.
    assert!(
        pers.touch_meta(key, Some("\"v1\""), None, Some("max-age=0"))
            .unwrap()
    );
    let ic_304 = ImageCache::new(Arc::new(|| {})).with_persistent_cache(pers.clone());
    let (nm_tx, nm_rx) = std::sync::mpsc::channel::<()>();
    let img_304 = ic_304.fetch_persistent(key, move |req| {
        assert_eq!(req.etag.as_deref(), Some("\"v1\""));
        nm_tx.send(()).ok();
        Ok(FetchResponse::NotModified {
            etag: Some("\"v1b\"".into()),
            last_modified: None,
            cache_control: Some("max-age=3600".into()),
        })
    });
    assert_eq!(img_304.wait(), Ok([1, 1]));
    nm_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    let deadline_304 = rune_core::time::now() + Duration::from_secs(5);
    while pers.get(key).and_then(|e| e.meta.etag).as_deref() != Some("\"v1b\"")
        && rune_core::time::now() < deadline_304
    {
        std::thread::yield_now();
    }
    assert_eq!(pers.get(key).unwrap().meta.etag.as_deref(), Some("\"v1b\""));

    // 4. Stale entry renders 1x1 immediately and hot-swaps to 2x2 once fetcher returns Fresh.
    assert!(
        pers.touch_meta(key, Some("\"v1b\""), None, Some("max-age=0"))
            .unwrap()
    );
    let (tx, rx) = std::sync::mpsc::channel::<()>();
    let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();
    let ic3 = ImageCache::new(Arc::new(|| {})).with_persistent_cache(pers.clone());
    let p2 = Arc::clone(&png2);
    let img3 = ic3.fetch_persistent(key, move |req| {
        assert_eq!(req.etag.as_deref(), Some("\"v1b\""));
        rx.recv_timeout(Duration::from_secs(5)).ok();
        done_tx.send(()).ok();
        Ok(FetchResponse::Fresh {
            bytes: p2,
            etag: Some("\"v2\"".into()),
            last_modified: None,
            cache_control: Some("max-age=3600".into()),
            content_type: Some("image/png".into()),
        })
    });
    assert_eq!(
        img3.wait(),
        Ok([1, 1]),
        "stale cached image must render before fetcher finishes"
    );
    assert_eq!(
        img3.with_mip(0, |w, h, b| (w, h, b.to_vec())),
        Some((1, 1, vec![255, 0, 0, 255]))
    );
    tx.send(()).unwrap();
    done_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    let deadline = rune_core::time::now() + Duration::from_secs(5);
    while img3.size() != Some([2, 2]) && rune_core::time::now() < deadline {
        std::thread::yield_now();
    }
    assert_eq!(
        img3.size(),
        Some([2, 2]),
        "handle must hot-swap to revalidated 2x2 image"
    );
    assert_eq!(img3.wait(), Ok([2, 2]));
    assert_eq!(
        img3.with_mip(0, |w, h, b| (w, h, b.to_vec())),
        Some((2, 2, green2x2.clone())),
        "with_mip must reflect hot-swapped green pixels"
    );
    assert_eq!(img3.to_rgba(), Some((2, 2, green2x2.clone())));
    assert_eq!(img3.mip_to_rgba(0), Some((2, 2, green2x2.clone())));
    assert_eq!(img3.mip_count(), 2);
    assert_eq!(img3.frame_ends(), None);
    assert_eq!(img3.decoded_bytes(), 2 * 2 * 4);
    assert_eq!(img3.pixels().to_rgba(), Some((2, 2, green2x2.clone())));
    assert_eq!(pers.get(key).unwrap().meta.etag.as_deref(), Some("\"v2\""));

    // 5. Expired entry with must-revalidate holds back stale pixels until revalidation completes.
    assert!(
        pers.touch_meta(
            key,
            Some("\"v2\""),
            None,
            Some("max-age=0, must-revalidate")
        )
        .unwrap()
    );
    let (mr_tx, mr_rx) = std::sync::mpsc::channel::<()>();
    let (mr_entered_tx, mr_entered_rx) = std::sync::mpsc::channel::<()>();
    let ic_mr = ImageCache::new(Arc::new(|| {})).with_persistent_cache(pers.clone());
    let img_mr = ic_mr.fetch_persistent(key, move |req| {
        assert_eq!(req.etag.as_deref(), Some("\"v2\""));
        mr_entered_tx.send(()).ok();
        mr_rx.recv_timeout(Duration::from_secs(5)).ok();
        Ok(FetchResponse::NotModified {
            etag: Some("\"v2b\"".into()),
            last_modified: None,
            cache_control: Some("max-age=3600".into()),
        })
    });
    mr_entered_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    assert!(
        !img_mr.is_ready(),
        "must-revalidate must not serve stale pixels before 304"
    );
    mr_tx.send(()).unwrap();
    assert_eq!(img_mr.wait(), Ok([2, 2]));
    assert_eq!(img_mr.mip_to_rgba(0), Some((2, 2, green2x2)));
    assert_eq!(pers.get(key).unwrap().meta.etag.as_deref(), Some("\"v2b\""));

    // 6. Expired must-revalidate entry propagates fetcher error instead of serving stale pixels.
    assert!(
        pers.touch_meta(key, Some("\"v2b\""), None, Some("no-cache"))
            .unwrap()
    );
    let ic_err = ImageCache::new(Arc::new(|| {})).with_persistent_cache(pers.clone());
    let img_err = ic_err.fetch_persistent(key, |_| Err(crate::ImageError("offline".into())));
    assert!(
        img_err.wait().is_err(),
        "must-revalidate must fail when revalidation fails"
    );
}

#[test]
fn disk_preserves_fresh_tmp_cleans_old_tmp_and_coordinates_shared_dir() {
    let dir = TempDir::new("concurrent-tmp");
    let cfg = PersistentCacheConfig::new()
        .with_max_bytes(20)
        .with_max_entries(2)
        .with_stale_tmp_age(Duration::from_secs(60));
    let ka = cache_key("shared-a");
    let kb = cache_key("shared-b");
    let kc = cache_key("shared-c");

    let c1 = PersistentCache::open_dir(&dir.0, cfg).unwrap();
    let c2 = PersistentCache::open_dir(&dir.0, cfg).unwrap();
    assert!(c1.put(ka, b"aaaaaaaa", CachedMeta::default()).unwrap());
    // Sibling instance discovers newly written key without reopen.
    assert_eq!(c2.get(ka).unwrap().bytes.as_ref(), b"aaaaaaaa");

    // Place a fresh .tmp (age ~0s) and an old .tmp (age 120s) in ka's bucket.
    let bucket = dir.0.join(&key_to_hex(ka)[..2]);
    let fresh_tmp = bucket.join("active.1.0.tmp");
    let old_tmp = bucket.join("stale.1.0.tmp");
    fs::write(&fresh_tmp, b"in-flight").unwrap();
    fs::write(&old_tmp, b"abandoned").unwrap();
    let old_time = rune_core::time::system_now() - Duration::from_secs(120);
    fs::OpenOptions::new()
        .write(true)
        .open(&old_tmp)
        .unwrap()
        .set_modified(old_time)
        .unwrap();

    let c3 = PersistentCache::open_dir(&dir.0, cfg).unwrap();
    assert!(c3.get(ka).is_some());
    assert!(
        fresh_tmp.exists(),
        "fresh .tmp from concurrent writer must not be deleted"
    );
    assert!(
        !old_tmp.exists(),
        "stale .tmp older than stale_tmp_age must be cleaned"
    );

    // Simulate external deletion before eviction: removing kb externally must not error or inflate
    // eviction count when c1 writes kc over capacity.
    assert!(c1.put(kb, b"bbbbbbbb", CachedMeta::default()).unwrap());
    let kb_hex = key_to_hex(kb);
    let kb_path = dir
        .0
        .join(&kb_hex[..2])
        .join(format!("{}.rnic", &kb_hex[2..]));
    fs::remove_file(&kb_path).unwrap();
    let ev_before = c1.stats().evictions;
    assert!(c1.put(kc, b"cccccccc", CachedMeta::default()).unwrap());
    assert_eq!(
        c1.stats().evictions,
        ev_before,
        "already-deleted entry must not count as evicted"
    );
    assert_eq!(c1.get(ka).unwrap().bytes.as_ref(), b"aaaaaaaa");
    assert_eq!(c1.get(kc).unwrap().bytes.as_ref(), b"cccccccc");
}

#[cfg(all(
    feature = "runtime",
    feature = "png",
    feature = "gif",
    feature = "animated"
))]
#[test]
fn stale_while_revalidate_drops_previous_decoded_slot_and_updates_frame_ends() {
    use std::sync::{Arc, Weak};

    use crate::{DecodedSlot, FetchResponse, ImageCache, encode_png_rgba8};

    let dir = TempDir::new("swr-drop");
    let pers = PersistentCache::open_dir(&dir.0, PersistentCacheConfig::new()).unwrap();
    let gif: Arc<[u8]> = crate::test_fixtures::encode_gif_solid_frames(
        8,
        8,
        &[([220, 40, 20, 255], 100), ([20, 40, 220, 255], 100)],
        true,
    )
    .into();
    let green2x2 = [0u8, 255, 0, 255].repeat(4);
    let png: Arc<[u8]> = encode_png_rgba8(2, 2, &green2x2).unwrap().into();
    let key = cache_key("https://example.com/banner.gif");

    // Seed an expired (no must-revalidate) 2-frame 8x8 animated GIF.
    let stale_meta = CachedMeta::from_headers(
        Some("\"g1\""),
        None,
        Some("max-age=0"),
        Some("image/gif"),
        None,
    )
    .unwrap();
    pers.put(key, &gif, stale_meta).unwrap();

    let (tx, rx) = std::sync::mpsc::channel::<()>();
    let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();
    let ic = ImageCache::new(Arc::new(|| {})).with_persistent_cache(pers);
    let png_clone = Arc::clone(&png);
    let img = ic.fetch_persistent(key, move |req| {
        assert_eq!(req.etag.as_deref(), Some("\"g1\""));
        rx.recv_timeout(Duration::from_secs(5)).ok();
        done_tx.send(()).ok();
        Ok(FetchResponse::Fresh {
            bytes: png_clone,
            etag: Some("\"p2\"".into()),
            last_modified: None,
            cache_control: Some("max-age=3600".into()),
            content_type: Some("image/png".into()),
        })
    });

    assert_eq!(img.wait(), Ok([8, 8]));
    assert!(img.is_animated());
    assert_eq!(img.frame_count(), 2);
    assert_eq!(img.frame_ends().map(<[f64]>::len), Some(2));
    assert!(img.duration().is_some());
    assert!(img.decoded_bytes() >= 8 * 8 * 4);

    let old_weak: Weak<crate::Decoded> = match img.decoded_slot() {
        Some(Ok(DecodedSlot::Swappable(slot))) => Arc::downgrade(&slot.current()),
        _ => panic!("expected Swappable decoded slot for stale persistent image"),
    };
    assert!(old_weak.upgrade().is_some());

    tx.send(()).unwrap();
    done_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    let deadline = rune_core::time::now() + Duration::from_secs(5);
    while (img.size() != Some([2, 2]) || img.frame_ends().is_some() || old_weak.upgrade().is_some())
        && rune_core::time::now() < deadline
    {
        std::thread::yield_now();
    }
    assert_eq!(img.size(), Some([2, 2]));
    assert!(!img.is_animated());
    assert_eq!(img.frame_count(), 1);
    assert_eq!(
        img.frame_ends(),
        None,
        "frame_ends must not return stale animation metadata after replacement"
    );
    assert_eq!(img.duration(), None);
    assert_eq!(
        img.decoded_bytes(),
        2 * 2 * 4,
        "decoded_bytes must match only the replacement 2x2 image"
    );
    assert!(
        old_weak.upgrade().is_none(),
        "original Decoded allocation must be dropped after replacement"
    );
    assert_eq!(img.to_rgba(), Some((2, 2, green2x2)));
}
