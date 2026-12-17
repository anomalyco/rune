use super::cache::{ChunkCache, ChunkCacheConfig, ChunkInsertOutcome};
use super::prefetch::{PrefetchConfig, RangeSpan, SeekCoalescer, coalesce_spans};
use super::protocol::ByteRange;
use std::sync::Arc;

#[test]
fn lru_cache_enforces_memory_byte_and_chunk_budgets() {
    let config = ChunkCacheConfig {
        chunk_size: 64,
        max_memory_bytes: 192, // at most 3 chunks of 64B
        max_chunks: 10,
        disk_cache_dir: None,
        max_disk_bytes: 0,
        stale_while_offline: true,
    };
    let mut cache = ChunkCache::new(config, "test-lru").unwrap();

    assert_eq!(cache.insert(0, Arc::from(vec![1u8; 64])), ChunkInsertOutcome::Inserted);
    assert_eq!(cache.insert(1, Arc::from(vec![2u8; 64])), ChunkInsertOutcome::Inserted);
    assert_eq!(cache.insert(2, Arc::from(vec![3u8; 64])), ChunkInsertOutcome::Inserted);

    // Touch chunk 0 so chunk 1 becomes the least recently used.
    assert_eq!(cache.get(0).unwrap().as_ref(), [1u8; 64].as_slice());

    // Inserting chunk 3 must evict chunk 1 (not chunk 0).
    assert_eq!(cache.insert(3, Arc::from(vec![4u8; 64])), ChunkInsertOutcome::Inserted);
    assert!(cache.contains_in_memory(0));
    assert!(!cache.contains_in_memory(1));
    assert!(cache.contains_in_memory(2));
    assert!(cache.contains_in_memory(3));

    let stats = cache.stats();
    assert_eq!(stats.memory_bytes, 192);
    assert_eq!(stats.memory_chunks, 3);
    assert_eq!(stats.evictions, 1);
    assert_eq!(stats.memory_hits, 1);

    // Oversized single chunk is rejected without disturbing existing entries.
    assert_eq!(cache.insert(9, Arc::from(vec![9u8; 256])), ChunkInsertOutcome::TooLarge);
    assert_eq!(cache.stats().memory_bytes, 192);

    // Replacing existing entry updates bytes cleanly.
    assert_eq!(cache.insert(2, Arc::from(vec![8u8; 32])), ChunkInsertOutcome::Replaced);
    assert_eq!(cache.stats().memory_bytes, 160);

    cache.invalidate_all();
    assert_eq!(cache.stats().memory_bytes, 0);
    assert_eq!(cache.stats().memory_chunks, 0);
    assert_eq!(cache.stats().invalidations, 1);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn disk_spill_promotes_evicted_chunks_and_enforces_disk_budget() {
    use std::sync::atomic::{AtomicU64, Ordering};
    static DIR_SEQ: AtomicU64 = AtomicU64::new(1);

    let seq = DIR_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "rune_media_remote_cache_test_{}_{seq}",
        std::process::id()
    ));

    let config = ChunkCacheConfig {
        chunk_size: 64,
        max_memory_bytes: 128, // 2 chunks in RAM
        max_chunks: 2,
        disk_cache_dir: Some(dir.clone()),
        max_disk_bytes: 128, // 2 chunks on disk
        stale_while_offline: true,
    };
    let mut cache = ChunkCache::new(config, "https://cdn.example.com/clip.mp4").unwrap();

    assert_eq!(cache.insert(0, Arc::from(vec![10u8; 64])), ChunkInsertOutcome::Inserted);
    assert_eq!(cache.insert(1, Arc::from(vec![11u8; 64])), ChunkInsertOutcome::Inserted);
    // Evicts chunk 0 -> spills chunk 0 to disk.
    assert_eq!(cache.insert(2, Arc::from(vec![12u8; 64])), ChunkInsertOutcome::Inserted);
    assert!(!cache.contains_in_memory(0));
    assert!(cache.contains(0));
    assert_eq!(cache.stats().disk_chunks, 1);
    assert_eq!(cache.stats().disk_bytes, 64);

    // Reading chunk 0 promotes it from disk back into RAM (evicting chunk 1 to disk).
    let restored = cache.get(0).unwrap();
    assert_eq!(restored.as_ref(), [10u8; 64].as_slice());
    assert_eq!(cache.stats().disk_hits, 1);
    assert!(cache.contains_in_memory(0));

    // Inserting 3 more chunks exercises disk eviction ceiling (disk_bytes must never exceed 128).
    for idx in 3..6 {
        let _outcome = cache.insert(idx, Arc::from(vec![idx as u8; 64]));
        assert!(cache.stats().disk_bytes <= 128);
    }
    assert!(cache.stats().disk_evictions >= 1);

    drop(cache);
    // Cleanup test directory (files were already removed by DiskStore::drop).
    if std::fs::remove_dir(&dir).is_err() {}
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn disk_spill_rejects_tampered_size_and_non_regular_files() {
    use std::sync::atomic::{AtomicU64, Ordering};
    static TAMPER_DIR_SEQ: AtomicU64 = AtomicU64::new(1);

    let seq = TAMPER_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "rune_media_remote_cache_tamper_{}_{seq}",
        std::process::id()
    ));

    let config = ChunkCacheConfig {
        chunk_size: 64,
        max_memory_bytes: 64, // 1 chunk in RAM so inserting chunk 1 spills chunk 0 to disk
        max_chunks: 1,
        disk_cache_dir: Some(dir.clone()),
        max_disk_bytes: 256,
        stale_while_offline: true,
    };
    let mut cache = ChunkCache::new(config, "https://cdn.example.com/tamper.mp4").unwrap();
    assert_eq!(cache.insert(0, Arc::from(vec![7u8; 64])), ChunkInsertOutcome::Inserted);
    assert_eq!(cache.insert(1, Arc::from(vec![8u8; 64])), ChunkInsertOutcome::Inserted);
    assert_eq!(cache.stats().disk_chunks, 1);

    let spilled_path = std::fs::read_dir(&dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| path.is_file())
        .unwrap();

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::symlink_metadata(&spilled_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    // Appending extra bytes beyond the recorded chunk length must be rejected by bounded read.
    std::fs::write(&spilled_path, vec![7u8; 128]).unwrap();
    assert!(cache.get(0).is_none());
    assert_eq!(cache.stats().disk_chunks, 0);
    let _ignored = std::fs::remove_file(&spilled_path);

    // Re-spill chunk 1, then replace with a symlink on Unix and verify symlink_metadata rejects it.
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        assert_eq!(cache.insert(2, Arc::from(vec![9u8; 64])), ChunkInsertOutcome::Inserted);
        let target = dir.join("symlink_target.bin");
        std::fs::write(&target, vec![8u8; 64]).unwrap();
        let chunk1_path = std::fs::read_dir(&dir)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .find(|path| {
                path.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.ends_with("0000000000000001.bin"))
            })
            .unwrap();
        std::fs::remove_file(&chunk1_path).unwrap();
        symlink(&target, &chunk1_path).unwrap();
        assert!(cache.get(1).is_none());
        assert_eq!(cache.stats().disk_chunks, 0);
        let _ignored = std::fs::remove_file(&chunk1_path);
        let _ignored = std::fs::remove_file(&target);
    }

    drop(cache);
    let _ignored = std::fs::remove_dir(&dir);
}

#[test]
fn seek_coalescer_plans_sequential_lookahead_and_invalidates_on_seek() {
    let mut coalescer = SeekCoalescer::new(PrefetchConfig {
        lookahead_chunks: 2,
        max_coalesce_chunks: 4,
        max_coalesce_gap_bytes: 128,
    });

    // First read at offset 0 (no prior read yet -> no lookahead yet).
    let p1 = coalescer.plan_read(0, 64, 1024, 64, 4096, |_| false);
    assert!(!p1.is_seek);
    assert_eq!(p1.fetch_ranges, vec![ByteRange::new(0, 63).unwrap()]);

    // Sequential read at offset 64 -> triggers 2-chunk lookahead, coalesced into one Range!
    let p2 = coalescer.plan_read(64, 64, 1024, 64, 4096, |idx| idx == 0);
    assert!(!p2.is_seek);
    assert_eq!(p2.generation, p1.generation);
    assert_eq!(p2.fetch_ranges, vec![ByteRange::new(64, 255).unwrap()]);

    // Random seek jump to offset 768 -> bumps generation and fetches ONLY target chunk (no wasted lookahead).
    let p3 = coalescer.plan_read(768, 64, 1024, 64, 4096, |idx| idx < 4);
    assert!(p3.is_seek);
    assert_ne!(p3.generation, p2.generation);
    assert_eq!(p3.fetch_ranges, vec![ByteRange::new(768, 831).unwrap()]);

    let gen_after_notify = coalescer.notify_seek(512);
    assert_ne!(gen_after_notify, p3.generation);
}

#[test]
fn coalesce_spans_merges_adjacent_and_splits_oversized() {
    let spans = [
        RangeSpan::new(500, 100),
        RangeSpan::new(0, 100),
        RangeSpan::new(120, 80), // gap of 20 <= 64 -> merged with [0..100)
    ];
    let merged = coalesce_spans(&spans, 64, 256, 1000);
    assert_eq!(
        merged,
        vec![
            ByteRange::new(0, 199).unwrap(),
            ByteRange::new(500, 599).unwrap(),
        ]
    );

    // Oversized single span splits strictly at max_span_bytes.
    let split = coalesce_spans(&[RangeSpan::new(0, 600)], 0, 256, 1000);
    assert_eq!(
        split,
        vec![
            ByteRange::new(0, 255).unwrap(),
            ByteRange::new(256, 511).unwrap(),
            ByteRange::new(512, 599).unwrap(),
        ]
    );
}
