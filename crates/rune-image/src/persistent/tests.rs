use core::time::Duration;
use std::fs;
use std::io::{Cursor, ErrorKind, Read};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use super::{
    CacheControl, CachedMeta, HEADER_BYTES, MAX_CONTENT_TYPE_BYTES, MAX_ETAG_BYTES,
    MAX_LAST_MOD_BYTES, PersistentCache, PersistentCacheConfig, PersistentCacheError, cache_key,
    cache_key_scoped, decode_entry, encode_entry, encode_prefix, key_to_hex, now_unix_secs,
    read_entry_from_file,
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

struct ChunkedReader<'a> {
    data: &'a [u8],
    step: usize,
    interrupt_on_empty: bool,
}

impl Read for ChunkedReader<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.data.is_empty() && self.interrupt_on_empty {
            self.interrupt_on_empty = false;
            return Err(ErrorKind::Interrupted.into());
        }
        let n = self.data.len().min(buf.len()).min(self.step);
        buf[..n].copy_from_slice(&self.data[..n]);
        self.data = &self.data[n..];
        Ok(n)
    }
}

fn fixed_meta(etag: &str) -> CachedMeta {
    CachedMeta {
        etag: Some(etag.into()),
        last_modified: Some("Wed, 01 Jan 2026 00:00:00 GMT".into()),
        content_type: Some("image/webp".into()),
        stored_at_secs: 1_700_000_000,
        last_accessed_secs: 1_700_000_123,
        expires_at_secs: Some(1_700_003_600),
        must_revalidate: true,
    }
}

#[test]
fn direct_io_prefix_and_reader_match_slice_codec() {
    let key = cache_key("https://example.com/direct-io.webp");
    let big: Vec<u8> = (0..131_149_usize)
        .map(|i| ((i * 31 + 17) & 0xff) as u8)
        .collect();
    let max_meta = CachedMeta {
        etag: Some("e".repeat(MAX_ETAG_BYTES).into()),
        last_modified: Some("m".repeat(MAX_LAST_MOD_BYTES).into()),
        content_type: Some("c".repeat(MAX_CONTENT_TYPE_BYTES).into()),
        stored_at_secs: 1_700_000_001,
        last_accessed_secs: 1_700_000_002,
        expires_at_secs: None,
        must_revalidate: false,
    };
    let cases: [(&[u8], CachedMeta); 3] = [
        (
            b"",
            CachedMeta {
                stored_at_secs: 1_700_000_000,
                last_accessed_secs: 1_700_000_000,
                ..CachedMeta::default()
            },
        ),
        (&big[..4_097], fixed_meta("\"v1\"")),
        (&big, max_meta),
    ];

    let max_entry = (big.len() as u64) + 16;
    for (payload, meta) in cases {
        let full = encode_entry(key, payload, &meta);
        let prefix = encode_prefix(key, payload, &meta);
        let mut combined = prefix.clone();
        combined.extend_from_slice(payload);
        assert_eq!(combined, full);
        assert_eq!(prefix.len() + payload.len(), full.len());

        let Some(expected) = decode_entry(&full, key, max_entry) else {
            panic!("decode_entry must accept valid encoded entry");
        };
        let mut cursor = Cursor::new(full.as_slice());
        let streamed = read_entry_from_file(&mut cursor, full.len() as u64, key, max_entry);
        assert_eq!(streamed.as_ref(), Some(&expected));

        let mut chunked = ChunkedReader {
            data: &full,
            step: 97,
            interrupt_on_empty: true,
        };
        let streamed_chunked =
            read_entry_from_file(&mut chunked, full.len() as u64, key, max_entry);
        assert_eq!(streamed_chunked.as_ref(), Some(&expected));
    }
}

#[test]
fn direct_io_reader_rejects_truncation_growth_and_header_mismatch() {
    let key = cache_key("https://example.com/reject.png");
    let payload = b"direct-io-payload-0123456789";
    let raw = encode_entry(key, payload, &fixed_meta("\"r1\""));
    let len = raw.len() as u64;
    let limit = 1_024_u64;

    // Truncated stream with stale (original) file_len in header, meta, and payload.
    for cut in [0, HEADER_BYTES - 1, HEADER_BYTES + 1, raw.len() - 1] {
        let mut r = Cursor::new(&raw[..cut]);
        assert!(read_entry_from_file(&mut r, len, key, limit).is_none());
    }

    // Trailing 1-byte growth after metadata length check.
    let mut grown = raw.clone();
    grown.push(0xAB);
    let mut r_grown = Cursor::new(grown.as_slice());
    assert!(read_entry_from_file(&mut r_grown, len, key, limit).is_none());

    // Declared file_len shorter/longer than header + meta + payload.
    let mut r_short_len = Cursor::new(raw.as_slice());
    assert!(read_entry_from_file(&mut r_short_len, len - 1, key, limit).is_none());
    let mut r_long_len = Cursor::new(raw.as_slice());
    assert!(read_entry_from_file(&mut r_long_len, len + 1, key, limit).is_none());

    // meta_len mismatch (both alone and paired with payload_len - 1 so file_len still matches).
    let mut bad_meta = raw.clone();
    let etag_len = u16::from_le_bytes([bad_meta[68], bad_meta[69]]) + 1;
    bad_meta[68..70].copy_from_slice(&etag_len.to_le_bytes());
    let mut r_meta = Cursor::new(bad_meta.as_slice());
    assert!(read_entry_from_file(&mut r_meta, len, key, limit).is_none());

    let mut bad_split = bad_meta;
    bad_split[76..84].copy_from_slice(&((payload.len() as u64) - 1).to_le_bytes());
    let mut r_split = Cursor::new(bad_split.as_slice());
    assert!(read_entry_from_file(&mut r_split, len, key, limit).is_none());

    // Oversized etag_len, bad magic/version/flags/reserved, wrong key, and header bounds.
    let mut bad_etag_cap = raw.clone();
    bad_etag_cap[68..70].copy_from_slice(&((MAX_ETAG_BYTES + 1) as u16).to_le_bytes());
    let mut r_etag_cap = Cursor::new(bad_etag_cap.as_slice());
    assert!(read_entry_from_file(&mut r_etag_cap, len, key, limit).is_none());

    let mut bad_magic = raw.clone();
    bad_magic[0] ^= b'X';
    let mut r_magic = Cursor::new(bad_magic.as_slice());
    assert!(read_entry_from_file(&mut r_magic, len, key, limit).is_none());

    let mut bad_ver = raw.clone();
    bad_ver[8..10].copy_from_slice(&2_u16.to_le_bytes());
    let mut r_ver = Cursor::new(bad_ver.as_slice());
    assert!(read_entry_from_file(&mut r_ver, len, key, limit).is_none());

    let mut bad_flags = raw.clone();
    bad_flags[10..12].copy_from_slice(&0x0004_u16.to_le_bytes());
    let mut r_flags = Cursor::new(bad_flags.as_slice());
    assert!(read_entry_from_file(&mut r_flags, len, key, limit).is_none());

    let mut bad_reserved = raw.clone();
    bad_reserved[74..76].copy_from_slice(&1_u16.to_le_bytes());
    let mut r_reserved = Cursor::new(bad_reserved.as_slice());
    assert!(read_entry_from_file(&mut r_reserved, len, key, limit).is_none());

    let wrong_key = cache_key("https://example.com/other-key.png");
    let mut r_key = Cursor::new(raw.as_slice());
    assert!(read_entry_from_file(&mut r_key, len, wrong_key, limit).is_none());

    let mut r_tiny_len = Cursor::new(raw.as_slice());
    assert!(read_entry_from_file(&mut r_tiny_len, (HEADER_BYTES - 1) as u64, key, limit).is_none());
    let mut r_huge_len = Cursor::new(raw.as_slice());
    assert!(read_entry_from_file(&mut r_huge_len, u64::MAX, key, limit).is_none());

    // payload_len mismatch (disagrees with file_len, overflows checked_add, or exceeds limit).
    let mut bad_plen = raw.clone();
    bad_plen[76..84].copy_from_slice(&((payload.len() as u64) + 1).to_le_bytes());
    let mut r_plen = Cursor::new(bad_plen.as_slice());
    assert!(read_entry_from_file(&mut r_plen, len, key, limit).is_none());

    let mut bad_overflow = raw.clone();
    bad_overflow[76..84].copy_from_slice(&u64::MAX.to_le_bytes());
    let mut r_overflow = Cursor::new(bad_overflow.as_slice());
    assert!(read_entry_from_file(&mut r_overflow, u64::MAX, key, u64::MAX).is_none());

    let mut r_over = Cursor::new(raw.as_slice());
    assert!(read_entry_from_file(&mut r_over, len, key, (payload.len() as u64) - 1).is_none());

    // Invalid UTF-8 in metadata prefix is rejected before payload read.
    let mut bad_utf8 = raw.clone();
    bad_utf8[HEADER_BYTES] = 0xFF;
    let mut r_utf8 = Cursor::new(bad_utf8.as_slice());
    assert!(read_entry_from_file(&mut r_utf8, len, key, limit).is_none());

    // Bad BLAKE3 digest in header is rejected.
    let mut bad_hash = raw.clone();
    bad_hash[84] ^= 0x01;
    let mut r_hash = Cursor::new(bad_hash.as_slice());
    assert!(read_entry_from_file(&mut r_hash, len, key, limit).is_none());

    // Flipped payload byte is rejected.
    let mut bad_body = raw;
    let last = bad_body.len() - 1;
    bad_body[last] ^= 0x80;
    let mut r_body = Cursor::new(bad_body.as_slice());
    assert!(read_entry_from_file(&mut r_body, len, key, limit).is_none());
}

#[test]
fn direct_io_disk_roundtrip_and_touch_meta() {
    let dir = TempDir::new("direct-io-disk");
    let big: Vec<u8> = (0..98_321_usize).map(|i| (i.wrapping_mul(13)) as u8).collect();
    for (idx, sync) in [false, true].into_iter().enumerate() {
        let cfg = PersistentCacheConfig::new()
            .with_max_bytes(512 * 1024)
            .with_max_entry_bytes(256 * 1024)
            .with_sync_writes(sync);
        let Ok(cache) = PersistentCache::open_dir(&dir.0, cfg) else {
            panic!("open_dir must succeed");
        };
        let k_empty = cache_key(&format!("https://example.com/empty-{idx}.bin"));
        let k_big = cache_key(&format!("https://example.com/big-{idx}.bin"));

        assert_eq!(cache.put(k_empty, b"", fixed_meta("\"e0\"")), Ok(true));
        let Some(hit_empty) = cache.get(k_empty) else {
            panic!("empty entry must hit");
        };
        assert!(hit_empty.bytes.is_empty());
        assert_eq!(hit_empty.meta.etag.as_deref(), Some("\"e0\""));

        assert_eq!(cache.put(k_big, &big, fixed_meta("\"b1\"")), Ok(true));
        let Some(hit_big) = cache.get(k_big) else {
            panic!("multi-KiB entry must hit");
        };
        assert_eq!(hit_big.bytes.as_ref(), big.as_slice());
        assert_eq!(hit_big.meta.content_type.as_deref(), Some("image/webp"));

        assert_eq!(
            cache.touch_meta(k_big, Some("\"b2\""), None, Some("max-age=900")),
            Ok(true)
        );
        let Some(hit_touched) = cache.get(k_big) else {
            panic!("touched entry must hit");
        };
        assert_eq!(hit_touched.bytes.as_ref(), big.as_slice());
        assert_eq!(hit_touched.meta.etag.as_deref(), Some("\"b2\""));
        assert_eq!(hit_touched.meta.content_type.as_deref(), Some("image/webp"));

        // Appending 1 trailing byte on disk triggers corruption eviction on get.
        let hex = key_to_hex(k_big);
        let path = dir.0.join(&hex[..2]).join(format!("{}.rnic", &hex[2..]));
        let Ok(mut on_disk) = fs::read(&path) else {
            panic!("cached file must exist on disk");
        };
        on_disk.push(0x00);
        assert!(fs::write(&path, &on_disk).is_ok());
        assert!(cache.get(k_big).is_none());
        assert!(!path.exists());
    }
}

struct HeaderOnlyReader {
    header: [u8; HEADER_BYTES],
    pos: usize,
}

impl Read for HeaderOnlyReader {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.pos >= self.header.len() {
            panic!("reader must not be polled past header");
        }
        let n = (self.header.len() - self.pos).min(buf.len());
        buf[..n].copy_from_slice(&self.header[self.pos..self.pos + n]);
        self.pos += n;
        Ok(n)
    }
}

#[test]
fn direct_io_reader_rejects_file_len_above_isize_max() {
    let key = cache_key("https://example.com/oversized.bin");
    let meta = CachedMeta {
        stored_at_secs: 1_700_000_000,
        last_accessed_secs: 1_700_000_000,
        ..CachedMeta::default()
    };
    let oversized_file_len = (isize::MAX as u64) + 1;
    let payload_len = oversized_file_len - (HEADER_BYTES as u64);
    let mut prefix = encode_prefix(key, b"", &meta);
    assert_eq!(prefix.len(), HEADER_BYTES);
    prefix[76..84].copy_from_slice(&payload_len.to_le_bytes());
    let Ok(header) = <[u8; HEADER_BYTES]>::try_from(prefix.as_slice()) else {
        panic!("empty-metadata prefix must equal HEADER_BYTES");
    };
    let mut reader = HeaderOnlyReader { header, pos: 0 };
    assert!(read_entry_from_file(&mut reader, oversized_file_len, key, u64::MAX).is_none());
    assert_eq!(reader.pos, 0);
}
