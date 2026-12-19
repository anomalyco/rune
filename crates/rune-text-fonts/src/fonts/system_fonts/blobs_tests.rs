use std::path::PathBuf;

use crate::fonts::blob::FontBlob as Blob;

use super::{
    BlobCache, IDLE_BLOB_BYTES, IDLE_BLOB_ENTRIES, load_blob, mapped_file_bytes, path_for_blob_id,
    preload_paths, trim_idle, try_cached_blob, try_cached_paths,
};

fn bundled_font(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../rune/assets").join(name)
}

#[test]
fn blob_cache_bounds_entries_and_bytes() {
    let mut cache = BlobCache::new(2, 1024);
    let a = PathBuf::from("a.ttf");
    let b = PathBuf::from("b.ttf");
    let c = PathBuf::from("c.ttf");
    let small = Blob::from_vec(vec![1u8; 100]);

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
    let huge = Blob::from_vec(vec![2u8; 2048]);
    cache.insert(PathBuf::from("huge.ttf"), Some(huge));
    assert_eq!(cache.len(), 2);

    // Entry fitting within max_bytes evicts oldest entries until under byte budget.
    let big = Blob::from_vec(vec![3u8; 950]);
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
    assert_eq!(path_for_blob_id(first.id()).as_ref(), Some(&path));
    assert_eq!(path_for_blob_id(Blob::from_vec(vec![0u8; 4]).id()), None);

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
    let held_blob = Blob::from_vec(vec![1u8; 4096]);
    cache.insert(held_path.clone(), Some(held_blob.clone()));
    assert_eq!(held_blob.strong_count(), 2);

    // Three unreferenced blobs (strong_count == 1 after dropping local handles), 2048 B each.
    let old_path = PathBuf::from("old.ttf");
    let mid_path = PathBuf::from("mid.ttf");
    let new_path = PathBuf::from("new.ttf");
    for p in [&old_path, &mid_path, &new_path] {
        cache.insert(p.clone(), Some(Blob::from_vec(vec![2u8; 2048])));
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

#[test]
fn blob_cache_idle_budget_evicts_unheld_to_4mib_and_8_entries_keeping_held() {
    assert_eq!(IDLE_BLOB_ENTRIES, 8);
    assert_eq!(IDLE_BLOB_BYTES, 4 * 1024 * 1024);

    let mut cache = BlobCache::new(64, 64 * 1024 * 1024);
    let one_mib = 1024 * 1024;

    // Two externally held blobs (strong_count == 2, 1 MiB each): must survive trim_idle intact.
    let held_a = Blob::from_vec(vec![1u8; one_mib]);
    let held_b = Blob::from_vec(vec![2u8; one_mib]);
    let held_a_path = PathBuf::from("held-a.ttf");
    let held_b_path = PathBuf::from("held-b.ttf");
    cache.insert(held_a_path.clone(), Some(held_a.clone()));
    cache.insert(held_b_path.clone(), Some(held_b.clone()));

    // Ten unreferenced fallback blobs (strong_count == 1, 1 MiB each = 10 MiB total unheld).
    for i in 0..10 {
        cache.insert(PathBuf::from(format!("fallback-{i}.ttc")), Some(Blob::from_vec(vec![3u8; one_mib])));
    }
    assert_eq!(cache.len(), 12);
    assert_eq!(cache.mapped_file_bytes(), 12 * one_mib);

    // Idle trim evicts unheld blobs down to <= IDLE_BLOB_BYTES (4 MiB) and <= IDLE_BLOB_ENTRIES (8)
    // while keeping every held FontContext/layout blob resident.
    cache.trim_idle(IDLE_BLOB_ENTRIES, IDLE_BLOB_BYTES);
    assert!(cache.get(&held_a_path).is_some(), "held_a stays resident across idle trim");
    assert!(cache.get(&held_b_path).is_some(), "held_b stays resident across idle trim");
    assert!(cache.len() <= IDLE_BLOB_ENTRIES, "len {} exceeds idle cap {IDLE_BLOB_ENTRIES}", cache.len());
    assert!(cache.bytes() <= IDLE_BLOB_BYTES, "bytes {} exceeds idle cap {IDLE_BLOB_BYTES}", cache.bytes());
    assert_eq!(cache.mapped_file_bytes(), cache.len() * one_mib);

    // Entry-count cap alone (total bytes well below 4 MiB) also trims unheld entries to <= 8
    // while preserving held entries.
    let mut small_cache = BlobCache::new(64, 64 * 1024 * 1024);
    let held_small = Blob::from_vec(vec![4u8; 4096]);
    let held_small_path = PathBuf::from("held-small.ttf");
    small_cache.insert(held_small_path.clone(), Some(held_small.clone()));
    for i in 0..12 {
        small_cache.insert(PathBuf::from(format!("small-{i}.ttf")), Some(Blob::from_vec(vec![5u8; 4096])));
    }
    small_cache.trim_idle(IDLE_BLOB_ENTRIES, IDLE_BLOB_BYTES);
    assert!(small_cache.get(&held_small_path).is_some());
    assert_eq!(small_cache.len(), IDLE_BLOB_ENTRIES);
    assert_eq!(small_cache.mapped_file_bytes(), IDLE_BLOB_ENTRIES * 4096);

    // Local SourceCache prunes its internal strong Blob ref before drop, so mapped blobs
    // return with strong_count() == 1 and stay evictable by trim_idle once unheld.
    let bundled = bundled_font("Inter-Regular.ttf");
    let mapped = super::super::mmap::load_file(&bundled).expect("bundled Inter-Regular.ttf must map");
    assert_eq!(mapped.strong_count(), 1, "map_font_file must return strong_count == 1");

    // Process-wide mapped_file_bytes reflects live cached file lengths (separate from rune.text.fonts).
    let cached = load_blob(&bundled).expect("bundled Inter-Regular.ttf must map via BlobCache");
    assert!(mapped_file_bytes() >= cached.as_ref().len());
    drop((held_a, held_b, held_small, mapped, cached));
}

#[test]
fn blob_cache_insert_into_collects_evicted_and_overwrites_negative_with_positive() {
    let mut cache = BlobCache::new(2, 1024);
    let mut evicted = Vec::new();
    let a_path = PathBuf::from("a.ttf");
    let b_path = PathBuf::from("b.ttf");
    let c_path = PathBuf::from("c.ttf");
    let a_blob = Blob::from_vec(vec![1u8; 100]);
    let b_blob = Blob::from_vec(vec![2u8; 200]);
    let c_blob = Blob::from_vec(vec![3u8; 300]);

    // Positive-over-negative: a cached None is replaced cleanly by a later Some(blob).
    cache.insert_into(a_path.clone(), None, &mut evicted);
    assert_eq!(cache.len(), 1);
    assert_eq!(cache.mapped_file_bytes(), 0);
    assert_eq!(cache.get(&a_path).map(|o| o.is_some()), Some(false));

    cache.insert_into(a_path.clone(), Some(a_blob.clone()), &mut evicted);
    assert!(evicted.is_empty());
    assert_eq!(cache.len(), 1);
    assert_eq!(cache.order.len(), 1, "overwriting negative entry must not duplicate order slot");
    assert_eq!(cache.mapped_file_bytes(), 100);
    assert_eq!(cache.bytes(), a_path.as_os_str().len() + 100);
    assert_eq!(cache.get(&a_path).flatten().map(|b| b.id()), Some(a_blob.id()));
    assert_eq!(cache.path_for_id(a_blob.id()), Some(a_path.clone()));

    // A later negative or competing positive insert must not overwrite an existing positive entry.
    cache.insert_into(a_path.clone(), None, &mut evicted);
    cache.insert_into(a_path.clone(), Some(b_blob.clone()), &mut evicted);
    assert_eq!(cache.get(&a_path).flatten().map(|b| b.id()), Some(a_blob.id()));

    // Capacity eviction returns evicted Blob handles in `evicted` so callers drop/unmap outside locks.
    cache.insert_into(b_path.clone(), Some(b_blob.clone()), &mut evicted);
    assert!(evicted.is_empty());
    cache.insert_into(c_path.clone(), Some(c_blob.clone()), &mut evicted);
    assert_eq!(evicted.len(), 1, "capacity eviction must hand oldest blob back for off-lock drop");
    assert_eq!(evicted[0].id(), a_blob.id());
    assert_eq!(cache.path_for_id(a_blob.id()), None);
    assert_eq!(cache.path_for_id(b_blob.id()), Some(b_path));
    assert_eq!(cache.path_for_id(c_blob.id()), Some(c_path));
    assert_eq!(cache.len(), 2);
    assert_eq!(cache.mapped_file_bytes(), 500);
}
