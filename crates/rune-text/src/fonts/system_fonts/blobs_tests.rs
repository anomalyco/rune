use std::path::PathBuf;
use std::sync::Arc;

use parley::fontique::Blob;

use super::{BlobCache, load_blob, preload_paths, trim_idle, try_cached_blob, try_cached_paths};

fn bundled_font(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../rune/assets").join(name)
}

#[test]
fn blob_cache_bounds_entries_and_bytes() {
    let mut cache = BlobCache::new(2, 1024);
    let a = PathBuf::from("a.ttf");
    let b = PathBuf::from("b.ttf");
    let c = PathBuf::from("c.ttf");
    let small = Blob::new(Arc::new(vec![1u8; 100]));

    cache.insert(a.clone(), Some(small.clone()));
    cache.insert(b.clone(), Some(small.clone()));
    assert_eq!(cache.len(), 2);
    assert!(cache.get(&a).is_some());
    assert!(cache.get(&b).is_some());

    // Third entry evicts oldest (a) to respect max_entries.
    cache.insert(c.clone(), Some(small.clone()));
    assert_eq!(cache.len(), 2);
    assert!(cache.get(&a).is_none());
    assert!(cache.get(&b).is_some());
    assert!(cache.get(&c).is_some());

    // Large entry exceeding max_bytes is skipped rather than clearing valid entries.
    let huge = Blob::new(Arc::new(vec![2u8; 2048]));
    cache.insert(PathBuf::from("huge.ttf"), Some(huge));
    assert_eq!(cache.len(), 2);

    // Entry fitting within max_bytes evicts oldest entries until under byte budget.
    let big = Blob::new(Arc::new(vec![3u8; 950]));
    cache.insert(PathBuf::from("big.ttf"), Some(big));
    assert_eq!(cache.len(), 1);
    assert!(cache.bytes() <= 1024);
}

#[test]
fn blob_cache_loads_bundled_font_and_hits_memory_cache() {
    let path = bundled_font("Inter-Regular.ttf");
    let first = load_blob(&path).expect("bundled Inter-Regular.ttf must map");
    assert!(!first.as_ref().is_empty());

    let cached = try_cached_blob(&path).expect("path must now be cached").expect("cached blob");
    assert_eq!(cached.id(), first.id(), "cached lookup must return the same shared Blob handle");

    let missing = PathBuf::from("definitely-nonexistent-rune-font-file.ttf");
    assert!(load_blob(&missing).is_none());
    assert_eq!(try_cached_blob(&missing).map(|o| o.is_some()), Some(false));

    let preloaded = preload_paths([path.clone(), missing.clone()]);
    assert_eq!(preloaded.len(), 1);
    assert_eq!(preloaded[0].0, path);

    let all_cached = try_cached_paths(&[path.clone(), missing]).expect("both paths are cached");
    assert_eq!(all_cached.len(), 1);
    assert_eq!(all_cached[0].1.id(), first.id());
}

#[test]
fn blob_cache_trim_idle_evicts_unreferenced_blobs_and_preserves_held() {
    let mut cache = BlobCache::new(16, 1024 * 1024);

    // Active blob held externally (strong_count == 2): must NOT be evicted even when over budget.
    let held_path = PathBuf::from("held.ttf");
    let held_blob = Blob::new(Arc::new(vec![1u8; 4096]));
    cache.insert(held_path.clone(), Some(held_blob.clone()));
    assert_eq!(held_blob.strong_count(), 2);

    // Three unreferenced blobs (strong_count == 1 after dropping local handles), 2048 B each.
    let old_path = PathBuf::from("old.ttf");
    let mid_path = PathBuf::from("mid.ttf");
    let new_path = PathBuf::from("new.ttf");
    for p in [&old_path, &mid_path, &new_path] {
        cache.insert(p.clone(), Some(Blob::new(Arc::new(vec![2u8; 2048]))));
    }
    // Negative cache entry (None) is also evictable.
    let miss_path = PathBuf::from("miss.ttf");
    cache.insert(miss_path.clone(), None);
    assert_eq!(cache.len(), 5);

    // Trim down to 2 entries / 7000 B: skips held_blob (4096 B, strong_count == 2), evicts
    // old_path, mid_path, new_path (strong_count == 1) until under byte & entry caps.
    cache.trim_idle(2, 7000);
    assert!(cache.get(&held_path).is_some(), "blob referenced by active FontContext/layout stays");
    assert!(cache.get(&old_path).is_none(), "oldest unreferenced blob evicted");
    assert!(cache.get(&mid_path).is_none(), "second unreferenced blob evicted");
    assert!(cache.len() <= 2, "entry count bounded to idle cap: {}", cache.len());
    assert!(cache.bytes() <= 7000, "bytes bounded to idle cap: {}", cache.bytes());

    // Dropping the external handle lets a subsequent trim_idle(0, 0) evict held_path too.
    drop(held_blob);
    cache.trim_idle(0, 0);
    assert_eq!(cache.len(), 0);
    assert_eq!(cache.bytes(), 0);

    // Process-wide trim_idle() runs safely even alongside live cached fonts.
    trim_idle();
}
