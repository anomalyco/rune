use std::io::Cursor;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock, mpsc};
use std::time::Duration;

use rune_core::{DotLottieLimits, LottieError};

use super::{LottieCache, LottieCacheConfig, LottieStatus, LottieUrlPolicy};
use crate::{ImageCache, ImageLimits};

const MOVING_RECT_JSON: &str = r##"{
  "v": "5.12.2",
  "nm": "Moving Rect",
  "fr": 60,
  "ip": 0,
  "op": 60,
  "w": 100,
  "h": 100,
  "layers": [
    {
      "ind": 1,
      "ty": 4,
      "ip": 0,
      "op": 60,
      "ks": {
        "p": { "a": 1, "k": [{ "t": 0, "s": [10, 50] }, { "t": 60, "s": [90, 50] }] },
        "a": { "a": 0, "k": [0, 0] },
        "s": { "a": 0, "k": [100, 100] },
        "r": { "a": 0, "k": 0 },
        "o": { "a": 0, "k": 100 }
      },
      "shapes": [
        { "ty": "rc", "p": { "a": 0, "k": [0, 0] }, "s": { "a": 0, "k": [20, 20] }, "r": { "a": 0, "k": 0 } },
        { "ty": "fl", "c": { "a": 0, "k": [1, 0, 0, 1] }, "o": { "a": 0, "k": 100 } }
      ]
    }
  ]
}"##;

fn make_box_json(name: &str, size: u32) -> String {
    format!(
        r##"{{
          "v": "5.12.2",
          "nm": "{name}",
          "fr": 60,
          "ip": 0,
          "op": 30,
          "w": {size},
          "h": {size},
          "layers": [
            {{
              "ind": 1,
              "ty": 4,
              "ip": 0,
              "op": 30,
              "ks": {{
                "p": {{ "a": 0, "k": [20, 20] }},
                "a": {{ "a": 0, "k": [0, 0] }},
                "s": {{ "a": 0, "k": [100, 100] }},
                "r": {{ "a": 0, "k": 0 }},
                "o": {{ "a": 0, "k": 100 }}
              }},
              "shapes": [
                {{ "ty": "rc", "p": {{ "a": 0, "k": [0, 0] }}, "s": {{ "a": 0, "k": [10, 10] }}, "r": {{ "a": 0, "k": 0 }} }},
                {{ "ty": "fl", "c": {{ "a": 0, "k": [0, 1, 0, 1] }}, "o": {{ "a": 0, "k": 100 }} }}
              ]
            }}
          ]
        }}"##
    )
}

fn make_png(w: u32, h: u32, rgba: [u8; 4]) -> Vec<u8> {
    let mut buf = Cursor::new(Vec::new());
    image::RgbaImage::from_pixel(w, h, image::Rgba(rgba))
        .write_to(&mut buf, image::ImageFormat::Png)
        .expect("encode png");
    buf.into_inner()
}

fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = !0u32;
    for &b in bytes {
        let mut c = (crc ^ u32::from(b)) & 0xff;
        for _ in 0..8 {
            c = if c & 1 != 0 { (c >> 1) ^ 0xedb8_8320 } else { c >> 1 };
        }
        crc = c ^ (crc >> 8);
    }
    !crc
}

fn build_stored_zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut offsets = Vec::with_capacity(entries.len());
    for &(name, data) in entries {
        offsets.push(out.len() as u32);
        let crc = crc32(data);
        let len = data.len() as u32;
        out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        out.extend_from_slice(&20u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(&(name.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(name.as_bytes());
        out.extend_from_slice(data);
    }
    let cd_offset = out.len() as u32;
    for (&(name, data), &off) in entries.iter().zip(&offsets) {
        let crc = crc32(data);
        let len = data.len() as u32;
        out.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
        out.extend_from_slice(&20u16.to_le_bytes());
        out.extend_from_slice(&20u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(&(name.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&off.to_le_bytes());
        out.extend_from_slice(name.as_bytes());
    }
    let cd_size = (out.len() as u32) - cd_offset;
    out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    out.extend_from_slice(&cd_size.to_le_bytes());
    out.extend_from_slice(&cd_offset.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out
}

#[test]
fn json_and_dotlottie_with_embedded_png_produce_identical_frames_and_decode_image() {
    let png = make_png(4, 3, [255, 64, 32, 255]);
    let json_with_img = r##"{
      "v": "5.12.2",
      "nm": "Moving Rect",
      "fr": 60,
      "ip": 0,
      "op": 60,
      "w": 100,
      "h": 100,
      "assets": [
        { "id": "img_0", "w": 4, "h": 3, "u": "i/", "p": "sprite.png", "e": 0 }
      ],
      "layers": [
        {
          "ind": 1,
          "ty": 4,
          "ip": 0,
          "op": 60,
          "ks": {
            "p": { "a": 1, "k": [{ "t": 0, "s": [10, 50] }, { "t": 60, "s": [90, 50] }] },
            "a": { "a": 0, "k": [0, 0] },
            "s": { "a": 0, "k": [100, 100] },
            "r": { "a": 0, "k": 0 },
            "o": { "a": 0, "k": 100 }
          },
          "shapes": [
            { "ty": "rc", "p": { "a": 0, "k": [0, 0] }, "s": { "a": 0, "k": [20, 20] }, "r": { "a": 0, "k": 0 } },
            { "ty": "fl", "c": { "a": 0, "k": [1, 0, 0, 1] }, "o": { "a": 0, "k": 100 } }
          ]
        }
      ]
    }"##;
    let manifest = r##"{"version":"2","initial":{"animation":"one"},"animations":[{"id":"one"},{"id":"two"}]}"##;
    let two_json = make_box_json("Second", 120);
    let zip = build_stored_zip(&[
        ("manifest.json", manifest.as_bytes()),
        ("a/one.json", json_with_img.as_bytes()),
        ("a/two.json", two_json.as_bytes()),
        ("i/sprite.png", &png),
    ]);

    let (tx, rx) = mpsc::channel();
    let waker = Arc::new(move || {
        tx.send(()).ok();
    });
    let images = Arc::new(ImageCache::new(waker.clone()));
    let cache = LottieCache::with_image_cache(waker, images, LottieCacheConfig::default());

    let h_json = cache.load(MOVING_RECT_JSON.as_bytes());
    let h_zip = cache.load(&zip[..]);
    let h_two = cache.load_animation(&zip[..], Some("two"));

    let anim_json = h_json.wait().expect("json anim");
    let anim_zip = h_zip.wait().expect("dotlottie default anim");
    let anim_two = h_two.wait().expect("dotlottie second anim");

    assert!(rx.recv_timeout(Duration::from_secs(5)).is_ok(), "waker must fire");
    assert_eq!(anim_json.sample_shape(0.5), anim_zip.sample_shape(0.5));
    assert_eq!(anim_two.name(), Some("Second"));
    assert_eq!(anim_two.size(), [120.0, 120.0]);
    assert_ne!(h_zip.id(), h_two.id(), "different animation ids use distinct cache keys");

    // Embedded PNG bytes are resolved on the animation metadata, but undrawable image assets are
    // not eagerly decoded by LottieCache until a drawable layer references them.
    assert!(anim_zip.image_asset("img_0").is_some_and(|a| a.is_resolved()));
    assert!(h_zip.images().is_empty(), "undrawable image assets must not be eagerly decoded");
    assert!(matches!(h_zip.status(), LottieStatus::Ready(_)));
    assert!(h_zip.control().is_some());

    // When an asset IS drawable, build_loaded_for_drawable_ids decodes it through ImageCache and
    // accounts for its full decoded RGBA8 + mip-chain bytes.
    let loaded = super::worker::build_loaded_for_drawable_ids(
        (*anim_zip).clone(),
        &["img_0"],
        cache.image_cache(),
        LottieCacheConfig::default().image_limits,
        DotLottieLimits::default().max_total_decompressed_bytes,
    )
    .expect("drawable sprite decodes cleanly");
    let img = loaded
        .images
        .iter()
        .find(|(id, _)| id == "img_0")
        .map(|(_, img)| img)
        .expect("drawable sprite handle");
    assert_eq!(img.wait(), Ok([4, 3]));
    assert!(loaded.estimated_bytes >= img.decoded_bytes());
}

#[test]
fn cache_deduplicates_parses_once_and_supports_keyed_and_asset_hits() {
    let parse_runs = Arc::new(AtomicUsize::new(0));
    let cache = LottieCache::new(Arc::new(|| {}));

    // 1. Two elements requesting the same bytes share one State / one parse.
    let a = cache.load(MOVING_RECT_JSON.as_bytes());
    let b = cache.load(MOVING_RECT_JSON.as_bytes());
    assert!(Arc::ptr_eq(a.state(), b.state()));
    let anim_a = a.wait().expect("anim a");
    let anim_b = b.wait().expect("anim b");
    assert!(Arc::ptr_eq(&anim_a, &anim_b));
    assert_eq!(cache.stats().hits, 1);

    // 2. load_async runs loader closure exactly once across repeated hits.
    let key = [42u8; 32];
    let runs_1 = Arc::clone(&parse_runs);
    let h1 = cache.load_async(key, None, move || {
        runs_1.fetch_add(1, Ordering::SeqCst);
        Ok(Arc::from(MOVING_RECT_JSON.as_bytes()))
    });
    assert!(h1.wait().is_ok());
    let runs_2 = Arc::clone(&parse_runs);
    let h2 = cache.load_async(key, None, move || {
        runs_2.fetch_add(1, Ordering::SeqCst);
        Ok(Arc::from(MOVING_RECT_JSON.as_bytes()))
    });
    assert!(Arc::ptr_eq(h1.state(), h2.state()));
    assert_eq!(parse_runs.load(Ordering::SeqCst), 1, "loader must run once");

    // 3. load_asset & load_keyed hit in O(1) without converting bytes on hit.
    let asset1 = cache.load_asset("builtin/spinner", MOVING_RECT_JSON.as_bytes());
    assert!(asset1.wait().is_ok());
    let asset2 = cache.load_asset("builtin/spinner", b"not even parsed on hit".as_slice());
    assert!(Arc::ptr_eq(asset1.state(), asset2.state()));

    let keyed1 = cache.load_keyed([9u8; 32], MOVING_RECT_JSON.as_bytes());
    assert!(keyed1.wait().is_ok());
    let keyed2 = cache.load_keyed([9u8; 32], b"ignored on hit".as_slice());
    assert!(Arc::ptr_eq(keyed1.state(), keyed2.state()));
}

#[test]
fn external_asset_resolver_callback_decodes_images_through_image_cache() {
    let png = make_png(6, 5, [0, 128, 255, 255]);
    let json = r##"{
      "v": "5.12.2",
      "nm": "External",
      "fr": 60,
      "ip": 0,
      "op": 10,
      "w": 64,
      "h": 64,
      "assets": [
        { "id": "hero_img", "w": 6, "h": 5, "u": "cdn/", "p": "hero.png", "e": 0 }
      ],
      "layers": []
    }"##;

    let cache = LottieCache::new(Arc::new(|| {}));
    let png_arc: Arc<[u8]> = Arc::from(png);
    let handle = cache.load_with_resolver([11u8; 32], json.as_bytes(), None, move |asset| {
        (asset.relative_path().as_deref() == Some("cdn/hero.png")).then(|| Arc::clone(&png_arc))
    });
    let anim = handle.wait().expect("resolved load");
    assert_eq!(anim.image_assets().len(), 1);
    assert!(anim.image_asset("hero_img").is_some_and(|a| a.is_resolved()));
    assert!(handle.images().is_empty(), "undrawable external image must not be eagerly decoded");

    let loaded = super::worker::build_loaded_for_drawable_ids(
        (*anim).clone(),
        &["hero_img"],
        cache.image_cache(),
        LottieCacheConfig::default().image_limits,
        DotLottieLimits::default().max_total_decompressed_bytes,
    )
    .expect("drawable external image decodes cleanly");
    let img = loaded
        .images
        .iter()
        .find(|(id, _)| id == "hero_img")
        .map(|(_, img)| img)
        .expect("decoded external image");
    assert_eq!(img.wait(), Ok([6, 5]));
    assert!(loaded.estimated_bytes >= img.decoded_bytes());
}

#[test]
fn bounded_lru_evicts_by_max_entries_and_max_bytes() {
    // 1. max_entries = 2 evicts the least-recently-used entry when a 3rd finishes.
    let cache = LottieCache::with_config(
        Arc::new(|| {}),
        LottieCacheConfig {
            max_entries: 2,
            max_bytes: 16 * 1024 * 1024,
            ..LottieCacheConfig::default()
        },
    );

    let j1 = make_box_json("One", 40);
    let j2 = make_box_json("Two", 50);
    let j3 = make_box_json("Three", 60);

    let h1 = cache.load(j1.as_bytes());
    assert!(h1.wait().is_ok());
    let h2 = cache.load(j2.as_bytes());
    assert!(h2.wait().is_ok());
    assert_eq!(cache.len(), 2);

    // Touch h1 so h2 becomes the LRU victim.
    let h1_hit = cache.load(j1.as_bytes());
    assert!(Arc::ptr_eq(h1.state(), h1_hit.state()));
    let id2 = h2.id();
    drop(h2);
    drop(h1_hit);

    let h3 = cache.load(j3.as_bytes());
    assert!(h3.wait().is_ok());
    assert_eq!(cache.len(), 2);
    assert_eq!(cache.stats().evictions, 1);

    // h1 is still retained in LRU; h2 was evicted and dropped so reloading creates a new State.
    let h1_again = cache.load(j1.as_bytes());
    assert!(Arc::ptr_eq(h1.state(), h1_again.state()));
    let h2_reloaded = cache.load(j2.as_bytes());
    assert_eq!(h2_reloaded.id(), id2);
    assert!(cache.stats().misses >= 4, "evicted h2 must be re-parsed as a miss");

    // 2. max_bytes budget caps retained bytes and shrinks immediately on set_budget.
    let one_bytes = h1.estimated_bytes();
    assert!(one_bytes > 0);
    cache.set_budget(64, one_bytes);
    assert!(cache.cached_bytes() <= one_bytes);
    assert!(cache.len() <= 1);

    // Item larger than max_bytes still loads cleanly without blowing the LRU budget.
    cache.set_budget(64, 1);
    assert_eq!(cache.len(), 0);
    assert_eq!(cache.cached_bytes(), 0);
    let big = cache.load(MOVING_RECT_JSON.as_bytes());
    assert!(big.wait().is_ok());
    assert_eq!(cache.len(), 0, "oversized entry must not be retained in LRU");
}

#[test]
fn dropped_pending_handle_cancels_without_waking() {
    let wakes = Arc::new(AtomicUsize::new(0));
    let wakes_cb = Arc::clone(&wakes);
    let cache = LottieCache::new(Arc::new(move || {
        wakes_cb.fetch_add(1, Ordering::SeqCst);
    }));

    let (gate_tx, gate_rx) = mpsc::channel();
    let pending = cache.load_gated([77u8; 32], MOVING_RECT_JSON.as_bytes(), gate_rx);
    assert!(pending.is_pending());
    drop(pending);
    gate_tx.send(()).expect("release worker");

    // Queue a second load to flush the worker pool cleanly, then check wakes == 1 (only second).
    let live = cache.load(MOVING_RECT_JSON.as_bytes());
    assert!(live.wait().is_ok());
    assert_eq!(
        wakes.load(Ordering::SeqCst),
        1,
        "dropped pending handle must not fire waker"
    );
}

#[test]
fn waker_runs_unlocked_and_recovers_from_poisoned_cache_mutex() {
    let slot: Arc<OnceLock<Arc<LottieCache>>> = Arc::new(OnceLock::new());
    let slot_waker = Arc::clone(&slot);
    let unlocked = Arc::new(AtomicBool::new(false));
    let unlocked_waker = Arc::clone(&unlocked);

    let cache = Arc::new(LottieCache::new(Arc::new(move || {
        if let Some(c) = slot_waker.get()
            && !matches!(c.inner.try_lock(), Err(std::sync::TryLockError::WouldBlock))
        {
            unlocked_waker.store(true, Ordering::SeqCst);
        }
    })));
    assert!(slot.set(Arc::clone(&cache)).is_ok());

    let to_poison = Arc::clone(&cache);
    let poisoned = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
        let _guard = to_poison.inner.lock().unwrap();
        panic!("poison LottieCache::inner");
    }));
    assert!(poisoned.is_err());

    let h = cache.load(MOVING_RECT_JSON.as_bytes());
    assert!(h.wait().is_ok());
    assert!(unlocked.load(Ordering::SeqCst), "waker must run with cache mutex unlocked");
}

#[test]
fn file_and_url_loading_and_ssrf_scheme_security_policy() {
    let dir = std::env::temp_dir().join(format!("rune-lottie-url-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    let json_path = dir.join("sample.json");
    std::fs::write(&json_path, MOVING_RECT_JSON).expect("write json");

    let cache = LottieCache::new(Arc::new(|| {}));

    // Load from filesystem via `file` and `url`.
    let by_file = cache.file(&json_path);
    assert_eq!(by_file.wait().expect("file load").name(), Some("Moving Rect"));
    let by_path_url = cache.url(json_path.to_str().unwrap());
    assert_eq!(by_path_url.wait().expect("path url").name(), Some("Moving Rect"));
    #[cfg(not(windows))]
    {
        let file_uri = format!("file://{}", json_path.display());
        assert_eq!(cache.url(&file_uri).wait().expect("file:// url").name(), Some("Moving Rect"));
    }

    // Strict SSRF & scheme rejection (fetcher must NEVER be invoked for blocked URLs).
    let strict = LottieUrlPolicy::strict();
    let blocked_urls = [
        "",
        "http://example.com/a.lottie",
        "javascript:alert(1)",
        "data:application/json;base64,e30=",
        "ftp://example.com/a.lottie",
        "gopher://127.0.0.1:70/",
        "blob:https://example.com/123",
        "https://localhost/a.lottie",
        "https://sub.localhost/a.lottie",
        "https://127.0.0.1/a.lottie",
        "https://127.1/a.lottie",
        "https://2130706433/a.lottie",
        "https://0x7f000001/a.lottie",
        "https://0.0.0.0/a.lottie",
        "https://0.1.2.3/a.lottie",
        "https://10.0.0.1/a.lottie",
        "https://172.16.0.1/a.lottie",
        "https://192.168.1.1/a.lottie",
        "https://169.254.169.254/latest/meta-data/",
        "https://100.64.0.1/a.lottie",
        "https://[::1]/a.lottie",
        "https://[::ffff:127.0.0.1]/a.lottie",
        "https://[::ffff:169.254.169.254]/a.lottie",
        "https://[64:ff9b::127.0.0.1]/a.lottie",
        "https://[64:ff9b::169.254.169.254]/a.lottie",
        "https://[2002:7f00:0001::1]/a.lottie",
        "https://[2002:a9fe:a9fe::1]/a.lottie",
        "https://[2001::1]/a.lottie",
        "https://[2001::4136:e378:8000:63bf:5601:5601]/a.lottie",
        "https://[2001:db8::1]/a.lottie",
        "https://[fe80::1]/a.lottie",
        "https://[fc00::1]/a.lottie",
        "https://metadata.google.internal/a.lottie",
        "https://user:pass@cdn.example.com/a.lottie",
        "//cdn.example.com/a.lottie",
        "../secret.lottie",
        "assets/../../etc/passwd",
        "https://cdn.example.com/a.lottie\r\nX-Inject: 1",
    ];

    for bad in blocked_urls {
        let called = Arc::new(AtomicBool::new(false));
        let called_cb = Arc::clone(&called);
        let h = cache.load_url_with_fetcher(bad, None, &strict, move |_, _| {
            called_cb.store(true, Ordering::SeqCst);
            Ok(Arc::from(MOVING_RECT_JSON.as_bytes()))
        });
        assert!(
            matches!(h.error(), Some(LottieError::UrlRejected(_))),
            "expected UrlRejected for {bad:?}, got {:?}",
            h.error()
        );
        assert!(!called.load(Ordering::SeqCst), "fetcher must not run for blocked URL {bad:?}");
    }

    // Valid public HTTPS URL passes policy and invokes fetcher once with max_archive_bytes.
    let fetch_hits = Arc::new(AtomicUsize::new(0));
    let fh1 = Arc::clone(&fetch_hits);
    let seen_max_bytes = Arc::new(AtomicUsize::new(0));
    let smb1 = Arc::clone(&seen_max_bytes);
    let ok_policy = LottieUrlPolicy::https_only().with_allowed_hosts(["cdn.example.com"]);
    let remote = cache.load_url_with_fetcher(
        "https://cdn.example.com/anim/hero.json",
        None,
        &ok_policy,
        move |_, max_bytes| {
            fh1.fetch_add(1, Ordering::SeqCst);
            smb1.store(max_bytes, Ordering::SeqCst);
            Ok(Arc::from(MOVING_RECT_JSON.as_bytes()))
        },
    );
    assert_eq!(remote.wait().expect("remote fetch").name(), Some("Moving Rect"));
    assert_eq!(fetch_hits.load(Ordering::SeqCst), 1);
    assert_eq!(seen_max_bytes.load(Ordering::SeqCst), DotLottieLimits::default().max_archive_bytes);

    // Host outside allowlist is rejected.
    let wrong_host = cache.load_url_with_fetcher(
        "https://other.example.com/hero.json",
        None,
        &ok_policy,
        |_, _| Ok(Arc::from(MOVING_RECT_JSON.as_bytes())),
    );
    assert!(matches!(wrong_host.error(), Some(LottieError::UrlRejected(_))));

    // Local dev policy explicitly permits http://127.0.0.1.
    let dev_policy = LottieUrlPolicy::allow_local_dev();
    let local_dev = cache.load_url_with_fetcher(
        "http://127.0.0.1:8080/dev.json",
        None,
        &dev_policy,
        |_, _| Ok(Arc::from(MOVING_RECT_JSON.as_bytes())),
    );
    assert_eq!(local_dev.wait().expect("local dev").name(), Some("Moving Rect"));

    // Tight limits on load_with_limits never poison a full-budget load of the same bytes.
    let tight = DotLottieLimits {
        lottie: rune_core::LottieLimits { max_bytes: 16, ..rune_core::LottieLimits::default() },
        ..DotLottieLimits::default()
    };
    let rejected = cache.load_with_limits(MOVING_RECT_JSON.as_bytes(), tight);
    assert!(matches!(rejected.wait(), Err(LottieError::InputTooLarge { .. })));
    let full = cache.load(MOVING_RECT_JSON.as_bytes());
    assert!(full.wait().is_ok());

    // Enforce image_limits in pre-flight before decoding any drawable image asset.
    let tiny_limits = ImageLimits::new().with_max_side(2);
    let tiny_img_cache = LottieCache::with_config(
        Arc::new(|| {}),
        LottieCacheConfig {
            image_limits: tiny_limits,
            ..LottieCacheConfig::default()
        },
    );
    let big_png = make_png(8, 8, [255, 0, 0, 255]);
    let manifest = r##"{"version":"2","animations":[{"id":"a"}]}"##;
    let img_json = r##"{"w":64,"h":64,"fr":60,"ip":0,"op":10,"assets":[{"id":"big","w":8,"h":8,"u":"i/","p":"big.png","e":0}],"layers":[]}"##;
    let img_zip = build_stored_zip(&[
        ("manifest.json", manifest.as_bytes()),
        ("a/a.json", img_json.as_bytes()),
        ("i/big.png", &big_png),
    ]);
    let h_img_lim = tiny_img_cache.load(&img_zip[..]);
    let anim_lim = h_img_lim.wait().expect("animation parses");
    assert!(h_img_lim.images().is_empty());
    let preflight_err = super::worker::build_loaded_for_drawable_ids(
        (*anim_lim).clone(),
        &["big"],
        tiny_img_cache.image_cache(),
        tiny_limits,
        DotLottieLimits::default().max_total_decompressed_bytes,
    );
    assert!(
        matches!(preflight_err, Err(LottieError::ImageAssetLimitExceeded { .. })),
        "8x8 drawable PNG must be rejected before decode by max_side(2)"
    );

    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn decoded_image_budget_blocks_svg_and_png_bombs_and_accounts_decoded_bytes_in_lru() {
    // 1. 16 inline 2048x2048 SVG data URIs with no drawable layers decode zero pixmaps and keep
    //    cache bytes tiny.
    let svg_uri = "data:image/svg+xml;base64,PHN2ZyB4bWxucz0iaHR0cDovL3d3dy53My5vcmcvMjAwMC9zdmciIHdpZHRoPSIyMDQ4IiBoZWlnaHQ9IjIwNDgiPjxyZWN0IHdpZHRoPSIyMDQ4IiBoZWlnaHQ9IjIwNDgiLz48L3N2Zz4=";
    let assets: Vec<String> = (0..16)
        .map(|i| {
            let pad = " ".repeat(i);
            format!(r#"{{"id":"svg_{i}","w":2048,"h":2048,"u":"","p":"{svg_uri}{pad}","e":1}}"#)
        })
        .collect();
    let svg_bomb_json = format!(
        r#"{{"w":100,"h":100,"fr":30,"ip":0,"op":10,"assets":[{}],"layers":[]}}"#,
        assets.join(","),
    );
    let cache = LottieCache::new(Arc::new(|| {}));
    let handle = cache.load(svg_bomb_json.as_bytes());
    let anim = handle.wait().expect("undrawable SVG assets load without decoding rasters");
    assert_eq!(anim.image_assets().len(), 16);
    assert!(handle.images().is_empty(), "undrawable inline SVGs must never be rasterized");
    assert!(
        handle.estimated_bytes() < 64 * 1024 && cache.cached_bytes() < 64 * 1024,
        "undrawable SVG assets must stay tiny in LRU (got {} / {})",
        handle.estimated_bytes(),
        cache.cached_bytes()
    );

    // 2. If those SVG assets WERE drawable, whole-animation pre-flight rejects them BEFORE
    //    rasterizing (each 2048x2048 SVG rasterizes at 2x = 4096x4096 = ~85 MiB with mips).
    #[cfg(feature = "svg")]
    {
        let ids: Vec<String> = (0..16).map(|i| format!("svg_{i}")).collect();
        let id_refs: Vec<&str> = ids.iter().map(String::as_str).collect();
        let err = super::worker::build_loaded_for_drawable_ids(
            (*anim).clone(),
            &id_refs,
            cache.image_cache(),
            ImageLimits::new(),
            32 * 1024 * 1024,
        );
        assert!(
            matches!(err, Err(LottieError::ImageAssetLimitExceeded { .. })),
            "drawable 16x 2048px SVG bomb must fail pre-flight before rasterization"
        );
    }

    // 3. Compressible PNG whose decoded RGBA8 + mip bytes exceed the whole-animation decoded budget
    //    is rejected before decode, while a smaller drawable PNG accounts decoded pixel bytes (not
    //    encoded PNG size) into estimated_bytes and LRU retention.
    let png_64 = make_png(64, 64, [12, 34, 56, 255]);
    assert!(png_64.len() < 1024, "solid 64x64 PNG compresses under 1 KB");
    let png_json = r#"{"w":64,"h":64,"fr":30,"ip":0,"op":10,"assets":[{"id":"p","w":64,"h":64,"u":"i/","p":"p.png","e":0}],"layers":[]}"#;
    let png_arc: Arc<[u8]> = Arc::from(png_64);
    let resolved_anim = rune_core::LottieAnimation::from_json_with_resolver(
        png_json.as_bytes(),
        &rune_core::LottieLimits::default(),
        |_| Some(Arc::clone(&png_arc)),
    )
    .expect("resolve 64x64 png");

    let over = super::worker::build_loaded_for_drawable_ids(
        resolved_anim.clone(),
        &["p"],
        cache.image_cache(),
        ImageLimits::new(),
        4_096,
    );
    assert!(matches!(over, Err(LottieError::ImageAssetLimitExceeded { max: 4_096 })));

    let loaded = super::worker::build_loaded_for_drawable_ids(
        resolved_anim,
        &["p"],
        cache.image_cache(),
        ImageLimits::new(),
        64 * 1024,
    )
    .expect("64x64 PNG fits 64 KiB decoded budget");
    let img = &loaded.images[0].1;
    assert_eq!(img.wait(), Ok([64, 64]));
    // Opaque 64x64 PNG starts with mip 0 (16,384 B) and materializes full mip chain (> 20 KB) on downscale.
    assert_eq!(img.decoded_bytes(), 64 * 64 * 4);
    assert_eq!(img.with_mip(1, |w, h, _| (w, h)), Some((32, 32)));
    let decoded_px_bytes = img.decoded_bytes();
    assert!(decoded_px_bytes > 20_000, "64x64 mip chain is > 20 KB, got {decoded_px_bytes}");
    assert!(
        loaded.estimated_bytes >= decoded_px_bytes,
        "estimated_bytes ({}) must count decoded pixels (>= {decoded_px_bytes}), not encoded PNG bytes",
        loaded.estimated_bytes
    );
    // LOTTIE_GAUGE tracks anim_bytes alone so embedded rasters in rune.image.caches are not double-counted.
    assert_eq!(loaded.anim_bytes, loaded.animation.estimated_bytes());
    assert!(loaded.anim_bytes < loaded.estimated_bytes);
    let state = Arc::new(super::handle::State::new([0xEE; 32], None, None));
    let mut guard = cache.inner.lock().unwrap();
    let before_gauge = guard.gauge_bytes();
    guard.retain_in_lru_with_gauge([0xEE; 32], state, loaded.estimated_bytes, loaded.anim_bytes);
    assert_eq!(guard.gauge_bytes() - before_gauge, loaded.anim_bytes);
}

#[test]
fn url_policy_canonicalizes_and_blocks_parser_differentials_and_unc_paths() {
    let strict = LottieUrlPolicy::strict();
    let bypass_urls = [
        " https://192.168.0.1/a.lottie",
        " //host/a.lottie",
        "https://cdn.example.com/a.lottie ",
        "https://%31%32%37.0.0.1/a.lottie",
        "https://127.0.0.1%2e/a.lottie",
        "https://\u{ff11}\u{ff12}\u{ff17}.0.0.1/a.lottie",
        "https://127\u{3002}0\u{3002}0\u{3002}1/a.lottie",
        "assets/%2e%2e/%2e%2e/x.json",
        "https://cdn.example.com/assets/%2e%2e/secret.json",
        "https://[64:ff9b:1::127.0.0.1]/a.lottie",
        "https://cdn.example.com\\@127.0.0.1/a.lottie",
        "https:\\\\127.0.0.1\\a.lottie",
        "/\\evil.com/a.lottie",
        "\\/evil.com/a.lottie",
        "\\\\host\\share\\a.lottie",
        "\\\\.\\NUL",
        "\\\\?\\C:\\a.lottie",
        "\\??\\C:\\a.lottie",
        "file:////host/share/a.lottie",
        "file://localhost//host/share/a.lottie",
        "file:///%5c%5chost%5cshare%5ca.lottie",
        "file:////./NUL",
        "https://0177.0.0.1/a.lottie",
        "https://cdn.example.com/a b.lottie",
    ];

    let cache = LottieCache::new(Arc::new(|| {}));
    for bad in bypass_urls {
        let called = Arc::new(AtomicBool::new(false));
        let called_cb = Arc::clone(&called);
        let h = cache.load_url_with_fetcher(bad, None, &strict, move |_, _| {
            called_cb.store(true, Ordering::SeqCst);
            Ok(Arc::from(MOVING_RECT_JSON.as_bytes()))
        });
        assert!(
            matches!(h.error(), Some(LottieError::UrlRejected(_))),
            "expected UrlRejected for {bad:?}, got {:?}",
            h.error()
        );
        assert!(!called.load(Ordering::SeqCst), "fetcher must not run for {bad:?}");
    }

    // Valid remote URL is parsed once and its canonical serialized form is passed to the fetcher.
    let seen_url: Arc<OnceLock<String>> = Arc::new(OnceLock::new());
    let seen_cb = Arc::clone(&seen_url);
    let policy = LottieUrlPolicy::https_only().with_allowed_hosts(["CDN.EXAMPLE.COM."]);
    let h = cache.load_url_with_fetcher(
        "HTTPS://CDN.EXAMPLE.COM:443/anim/hero.json",
        None,
        &policy,
        move |validated_url, _| {
            seen_cb.set(validated_url.to_owned()).ok();
            Ok(Arc::from(MOVING_RECT_JSON.as_bytes()))
        },
    );
    assert!(h.wait().is_ok());
    assert_eq!(
        seen_url.get().map(String::as_str),
        Some("https://cdn.example.com/anim/hero.json"),
        "fetcher must receive the canonical serialized URL"
    );

    // Public IPv6 literal is canonicalized to RFC 5952 form before reaching the fetcher.
    let seen_v6: Arc<OnceLock<String>> = Arc::new(OnceLock::new());
    let seen_v6_cb = Arc::clone(&seen_v6);
    let h_v6 = cache.load_url_with_fetcher(
        "https://[2606:4700:4700:0000:0000:0000:0000:1111]/a.json",
        None,
        &LottieUrlPolicy::https_only(),
        move |validated_url, _| {
            seen_v6_cb.set(validated_url.to_owned()).ok();
            Ok(Arc::from(MOVING_RECT_JSON.as_bytes()))
        },
    );
    assert!(h_v6.wait().is_ok());
    assert_eq!(
        seen_v6.get().map(String::as_str),
        Some("https://[2606:4700:4700::1111]/a.json")
    );
}

#[test]
fn lottie_gauge_tracks_lru_lifecycle_and_releases_on_drop() {
    use super::cache::LOTTIE_GAUGE;

    assert_eq!(LOTTIE_GAUGE.name(), "rune.image.lottie");
    assert_eq!(LOTTIE_GAUGE.kind(), procwatch::GaugeKind::Heap);

    let (tx, rx) = mpsc::channel();
    let waker = Arc::new(move || {
        tx.send(()).ok();
    });
    let cache = LottieCache::new(waker);

    let a = cache.load_asset("gauge-a", make_box_json("gauge-a", 48).into_bytes());
    let b = cache.load_asset("gauge-b", make_box_json("gauge-b", 64).into_bytes());
    assert!(a.wait().is_ok());
    assert!(b.wait().is_ok());
    assert!(rx.recv_timeout(Duration::from_secs(5)).is_ok());
    assert!(rx.recv_timeout(Duration::from_secs(5)).is_ok());

    let expected = a.estimated_bytes() + b.estimated_bytes();
    assert!(expected > 0);
    assert_eq!(cache.cached_bytes(), expected);
    assert_eq!(cache.inner.lock().unwrap().gauge_bytes(), expected);
    if procwatch::gauges_enabled() {
        assert!(
            procwatch::gauges()
                .iter()
                .any(|(name, _)| *name == "rune.image.lottie"),
            "rune.image.lottie must register in procwatch::gauges()"
        );
        assert!(LOTTIE_GAUGE.get() >= expected as i64);
    }

    // Evicting one entry updates both cached_bytes and lease.
    assert!(cache.evict(a.id()));
    assert_eq!(cache.cached_bytes(), b.estimated_bytes());
    assert_eq!(cache.inner.lock().unwrap().gauge_bytes(), b.estimated_bytes());

    // Tightening budget evicts remaining entry and zeroes lease.
    cache.set_budget(1, b.estimated_bytes().saturating_sub(1));
    assert_eq!(cache.cached_bytes(), 0);
    assert_eq!(cache.inner.lock().unwrap().gauge_bytes(), 0);

    // Reload and verify clear() zeroes lease.
    cache.set_budget(8, 32 * 1024 * 1024);
    let c = cache.load_asset("gauge-c", make_box_json("gauge-c", 32).into_bytes());
    assert!(c.wait().is_ok());
    assert!(rx.recv_timeout(Duration::from_secs(5)).is_ok());
    assert_eq!(cache.inner.lock().unwrap().gauge_bytes(), c.estimated_bytes());

    cache.clear();
    assert_eq!(cache.cached_bytes(), 0);
    assert_eq!(cache.inner.lock().unwrap().gauge_bytes(), 0);

    // Reload one more entry and drop cache to ensure Lease::drop releases bytes cleanly.
    let d = cache.load_asset("gauge-d", make_box_json("gauge-d", 32).into_bytes());
    assert!(d.wait().is_ok());
    assert!(rx.recv_timeout(Duration::from_secs(5)).is_ok());
    assert!(cache.inner.lock().unwrap().gauge_bytes() > 0);
    drop(d);
    drop(cache);
    if procwatch::gauges_enabled() {
        assert!(LOTTIE_GAUGE.get() >= 0);
    }
}

#[test]
fn rest_drops_unmounted_entries_and_keeps_mounted_handles_alive_and_deduplicated() {
    let (tx, rx) = mpsc::channel();
    let waker = Arc::new(move || {
        tx.send(()).ok();
    });
    let cache = LottieCache::new(waker);

    let mounted_bytes = make_box_json("rest-mounted", 64).into_bytes();
    let unmounted_bytes = make_box_json("rest-unmounted", 96).into_bytes();
    let mounted = cache.load_asset("rest-mounted", mounted_bytes.clone());
    let unmounted = cache.load_asset("rest-unmounted", unmounted_bytes.clone());
    assert!(mounted.wait().is_ok());
    assert!(unmounted.wait().is_ok());
    assert!(rx.recv_timeout(Duration::from_secs(5)).is_ok());
    assert!(rx.recv_timeout(Duration::from_secs(5)).is_ok());

    let mounted_sz = mounted.estimated_bytes();
    let unmounted_sz = unmounted.estimated_bytes();
    assert_eq!(cache.len(), 2);
    assert_eq!(cache.cached_bytes(), mounted_sz + unmounted_sz);

    // Drop the unmounted handle while keeping `mounted` live, then rest.
    drop(unmounted);
    let evictions_before = cache.stats().evictions;
    cache.rest();

    assert_eq!(cache.len(), 1, "rest() drops unmounted strong_count == 1 entries");
    assert_eq!(cache.stats().evictions, evictions_before + 1);
    assert_eq!(cache.cached_bytes(), mounted_sz);
    assert_eq!(cache.inner.lock().unwrap().gauge_bytes(), mounted_sz);
    assert_eq!(cache.inner.lock().unwrap().weak_map_len(), 1);
    assert!(mounted.animation().is_some(), "mounted handle stays valid after rest()");

    // Mounted animation remains deduplicated in weak_map (cache hit, exact same State Arc).
    let hits_before = cache.stats().hits;
    let mounted_again = cache.load_asset("rest-mounted", mounted_bytes);
    assert!(Arc::ptr_eq(mounted.state(), mounted_again.state()));
    assert_eq!(cache.stats().hits, hits_before + 1);

    // Dropped unmounted animation must re-parse as a miss.
    let misses_before = cache.stats().misses;
    let reloaded = cache.load_asset("rest-unmounted", unmounted_bytes);
    assert!(reloaded.wait().is_ok());
    assert!(rx.recv_timeout(Duration::from_secs(5)).is_ok());
    assert_eq!(cache.stats().misses, misses_before + 1);

    // Dropping all caller handles and resting clears everything to 0.
    drop(mounted);
    drop(mounted_again);
    drop(reloaded);
    cache.rest();
    assert!(cache.is_empty());
    assert_eq!(cache.cached_bytes(), 0);
    assert_eq!(cache.inner.lock().unwrap().gauge_bytes(), 0);
    assert_eq!(cache.inner.lock().unwrap().weak_map_len(), 0);
}

#[test]
fn trim_unused_caps_unmounted_to_4mib_sweeps_dead_weaks_and_preserves_mounted() {
    use super::handle::State;

    const MIB: usize = 1024 * 1024;
    let (tx, rx) = mpsc::channel();
    let waker = Arc::new(move || {
        tx.send(()).ok();
    });
    let cache = LottieCache::new(waker);

    // One real mounted Lottie animation.
    let mounted_json = make_box_json("trim-mounted", 64).into_bytes();
    let mounted = cache.load_asset("trim-mounted", mounted_json.clone());
    assert!(mounted.wait().is_ok());
    assert!(rx.recv_timeout(Duration::from_secs(5)).is_ok());
    let mounted_real_sz = mounted.estimated_bytes();

    // Add synthetic mounted (6 MiB) + 3 unmounted entries (3 MiB oldest, 2 MiB mid, 2 MiB newest)
    // plus one dead weak entry so total unmounted (7 MiB) exceeds the 4 MiB trim cap.
    let id_mounted_big = [1u8; 32];
    let id_unmounted_old = [2u8; 32];
    let id_unmounted_mid = [3u8; 32];
    let id_unmounted_new = [4u8; 32];
    let id_dead_weak = [5u8; 32];

    let mounted_big_pin = Arc::new(State::new(id_mounted_big, None, None));
    let unmounted_old = Arc::new(State::new(id_unmounted_old, None, None));
    let unmounted_mid = Arc::new(State::new(id_unmounted_mid, None, None));
    let unmounted_new = Arc::new(State::new(id_unmounted_new, None, None));
    let dead_weak = {
        let tmp = Arc::new(State::new(id_dead_weak, None, None));
        Arc::downgrade(&tmp)
    };
    assert_eq!(dead_weak.strong_count(), 0);

    {
        let mut guard = cache.inner.lock().unwrap();
        guard.insert_weak_for_test(id_mounted_big, Arc::downgrade(&mounted_big_pin));
        guard.retain_in_lru(id_mounted_big, Arc::clone(&mounted_big_pin), 6 * MIB);

        guard.insert_weak_for_test(id_unmounted_old, Arc::downgrade(&unmounted_old));
        guard.retain_in_lru(id_unmounted_old, unmounted_old, 3 * MIB);

        guard.insert_weak_for_test(id_unmounted_mid, Arc::downgrade(&unmounted_mid));
        guard.retain_in_lru(id_unmounted_mid, unmounted_mid, 2 * MIB);

        guard.insert_weak_for_test(id_unmounted_new, Arc::downgrade(&unmounted_new));
        guard.retain_in_lru(id_unmounted_new, unmounted_new, 2 * MIB);

        guard.insert_weak_for_test(id_dead_weak, dead_weak);
    }

    assert_eq!(cache.cached_bytes(), mounted_real_sz + 13 * MIB);
    assert_eq!(cache.inner.lock().unwrap().gauge_bytes(), mounted_real_sz + 13 * MIB);

    // trim_unused() evicts oldest unmounted (3 MiB) to cap unmounted bytes at 4 MiB, sweeps dead
    // weak_map entries, and keeps both mounted entries intact.
    let evictions_before_trim = cache.stats().evictions;
    cache.trim_unused();

    let expected_after_trim = mounted_real_sz + 6 * MIB + 4 * MIB;
    assert_eq!(cache.stats().evictions, evictions_before_trim + 1);
    assert_eq!(cache.cached_bytes(), expected_after_trim);
    assert_eq!(cache.inner.lock().unwrap().gauge_bytes(), expected_after_trim);
    assert_eq!(
        cache.len(),
        4,
        "mounted real + mounted 6 MiB + 2 newest unmounted (2+2 MiB) stay resident"
    );
    assert_eq!(
        cache.inner.lock().unwrap().weak_map_len(),
        4,
        "dead weak and evicted oldest unmounted weak must be swept"
    );
    assert!(mounted.animation().is_some());
    assert!(Arc::ptr_eq(
        mounted.state(),
        cache.load_asset("trim-mounted", mounted_json).state()
    ));

    // Dropping the mounted pin and resting reclaims the synthetic 6 MiB + remaining 4 MiB unmounted.
    drop(mounted_big_pin);
    cache.rest();
    assert_eq!(cache.cached_bytes(), mounted_real_sz);
    assert_eq!(cache.inner.lock().unwrap().gauge_bytes(), mounted_real_sz);
    assert_eq!(cache.len(), 1);
}
