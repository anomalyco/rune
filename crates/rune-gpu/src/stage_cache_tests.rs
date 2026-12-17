use crate::types::ShaderRuntimeChecks;

use super::{
    DEFAULT_MAX_STAGE_BYTES, DEFAULT_MAX_STAGE_ENTRIES, ShaderStageCache, StageCacheKey,
    StageCacheKeyBuilder,
};

fn sample_key(
    source: &str,
    stage: u8,
    entry: Option<&str>,
    constants: &[(&str, f64)],
    checks: ShaderRuntimeChecks,
    points: bool,
    immediates: Option<u8>,
    sizes: Option<u8>,
    mutable: bool,
) -> StageCacheKey {
    let hash = rune_core::blake3::hash(source.as_bytes());
    let mut b = StageCacheKeyBuilder::new(hash.as_bytes(), stage, entry, checks, points);
    b.constants(constants);
    b.resources_header(immediates, sizes, 1);
    b.resource(0, 1, Some(2), None, None, None, mutable);
    b.finish()
}

#[test]
fn cache_key_distinguishes_every_translation_input() {
    let base = sample_key(
        "fn fs_main() {}",
        1,
        Some("fs_main"),
        &[("USE_FOG", 1.0)],
        ShaderRuntimeChecks::checked(),
        false,
        Some(0),
        Some(3),
        false,
    );

    // Identical inputs produce identical keys.
    assert_eq!(
        base,
        sample_key(
            "fn fs_main() {}",
            1,
            Some("fs_main"),
            &[("USE_FOG", 1.0)],
            ShaderRuntimeChecks::checked(),
            false,
            Some(0),
            Some(3),
            false,
        )
    );

    // Every individual parameter changes the key.
    assert_ne!(base, sample_key("fn fs_main() { let x = 1; }", 1, Some("fs_main"), &[("USE_FOG", 1.0)], ShaderRuntimeChecks::checked(), false, Some(0), Some(3), false));
    assert_ne!(base, sample_key("fn fs_main() {}", 0, Some("fs_main"), &[("USE_FOG", 1.0)], ShaderRuntimeChecks::checked(), false, Some(0), Some(3), false));
    assert_ne!(base, sample_key("fn fs_main() {}", 1, None, &[("USE_FOG", 1.0)], ShaderRuntimeChecks::checked(), false, Some(0), Some(3), false));
    assert_ne!(base, sample_key("fn fs_main() {}", 1, Some("fs_alt"), &[("USE_FOG", 1.0)], ShaderRuntimeChecks::checked(), false, Some(0), Some(3), false));
    assert_ne!(base, sample_key("fn fs_main() {}", 1, Some("fs_main"), &[("USE_FOG", 0.0)], ShaderRuntimeChecks::checked(), false, Some(0), Some(3), false));
    assert_ne!(base, sample_key("fn fs_main() {}", 1, Some("fs_main"), &[], ShaderRuntimeChecks::checked(), false, Some(0), Some(3), false));
    assert_ne!(base, sample_key("fn fs_main() {}", 1, Some("fs_main"), &[("USE_FOG", 1.0)], ShaderRuntimeChecks::unchecked(), false, Some(0), Some(3), false));
    assert_ne!(base, sample_key("fn fs_main() {}", 1, Some("fs_main"), &[("USE_FOG", 1.0)], ShaderRuntimeChecks::checked(), true, Some(0), Some(3), false));
    assert_ne!(base, sample_key("fn fs_main() {}", 1, Some("fs_main"), &[("USE_FOG", 1.0)], ShaderRuntimeChecks::checked(), false, None, Some(3), false));
    assert_ne!(base, sample_key("fn fs_main() {}", 1, Some("fs_main"), &[("USE_FOG", 1.0)], ShaderRuntimeChecks::checked(), false, Some(0), Some(4), false));
    assert_ne!(base, sample_key("fn fs_main() {}", 1, Some("fs_main"), &[("USE_FOG", 1.0)], ShaderRuntimeChecks::checked(), false, Some(0), Some(3), true));

    // Distinguishes external-texture slots and sampler/texture slots.
    let hash = rune_core::blake3::hash(b"ext");
    let mut b1 = StageCacheKeyBuilder::new(hash.as_bytes(), 1, Some("fs"), ShaderRuntimeChecks::checked(), false);
    b1.constants(&[]).resources_header(None, None, 1).resource(0, 0, None, None, None, Some(([0, 1, 2], 4)), false);
    let mut b2 = StageCacheKeyBuilder::new(hash.as_bytes(), 1, Some("fs"), ShaderRuntimeChecks::checked(), false);
    b2.constants(&[]).resources_header(None, None, 1).resource(0, 0, None, None, None, Some(([0, 1, 3], 4)), false);
    assert_ne!(b1.finish(), b2.finish());

    // Prefix-collision resistance between constant names.
    let k_ab_c = sample_key("s", 1, Some("f"), &[("ab", 1.0), ("c", 2.0)], ShaderRuntimeChecks::checked(), false, None, None, false);
    let k_a_bc = sample_key("s", 1, Some("f"), &[("a", 1.0), ("bc", 2.0)], ShaderRuntimeChecks::checked(), false, None, None, false);
    assert_ne!(k_ab_c, k_a_bc);
}

#[test]
fn lru_eviction_and_concurrent_insert_dedup() {
    let mut cache: ShaderStageCache<u32> = ShaderStageCache::with_limits(2, 1024);
    assert!(cache.is_empty());
    assert_eq!(cache.total_bytes(), 0);
    assert_eq!(DEFAULT_MAX_STAGE_ENTRIES, 256);
    assert_eq!(DEFAULT_MAX_STAGE_BYTES, 16 * 1024 * 1024);

    let k1 = sample_key("s1", 1, Some("fs"), &[], ShaderRuntimeChecks::checked(), false, None, None, false);
    let k2 = sample_key("s2", 1, Some("fs"), &[], ShaderRuntimeChecks::checked(), false, None, None, false);
    let k3 = sample_key("s3", 1, Some("fs"), &[], ShaderRuntimeChecks::checked(), false, None, None, false);

    let g = cache.generation();
    assert!(cache.insert_if_gen(k1, g, 100, || 10).is_empty());
    assert!(cache.insert_if_gen(k2, g, 200, || 20).is_empty());
    assert_eq!(cache.len(), 2);
    assert_eq!(cache.total_bytes(), 300);

    // Concurrent duplicate insert keeps winner, leaves total_bytes unchanged, and skips make_value.
    let mut called = false;
    assert!(cache
        .insert_if_gen(k1, g, 999, || {
            called = true;
            99
        })
        .is_empty());
    assert!(!called);
    assert_eq!(cache.total_bytes(), 300);
    assert_eq!(cache.get(&k1), Some(10));

    // k1 was just touched, so inserting k3 evicts k2 (LRU) and returns it to drop outside lock.
    assert_eq!(cache.insert_if_gen(k3, g, 150, || 30), vec![20]);
    assert_eq!(cache.len(), 2);
    assert_eq!(cache.total_bytes(), 250);
    assert_eq!(cache.get(&k1), Some(10));
    assert_eq!(cache.get(&k2), None);
    assert_eq!(cache.get(&k3), Some(30));
}

#[test]
fn byte_budget_evicts_multiple_lru_entries_and_skips_oversized() {
    let mut cache: ShaderStageCache<u32> = ShaderStageCache::with_limits(16, 500);
    let k1 = sample_key("b1", 1, Some("fs"), &[], ShaderRuntimeChecks::checked(), false, None, None, false);
    let k2 = sample_key("b2", 1, Some("fs"), &[], ShaderRuntimeChecks::checked(), false, None, None, false);
    let k3 = sample_key("b3", 1, Some("fs"), &[], ShaderRuntimeChecks::checked(), false, None, None, false);
    let k4 = sample_key("b4", 1, Some("fs"), &[], ShaderRuntimeChecks::checked(), false, None, None, false);
    let k_huge = sample_key("huge", 1, Some("fs"), &[], ShaderRuntimeChecks::checked(), false, None, None, false);

    let g = cache.generation();
    assert!(cache.insert_if_gen(k1, g, 150, || 1).is_empty());
    assert!(cache.insert_if_gen(k2, g, 150, || 2).is_empty());
    assert!(cache.insert_if_gen(k3, g, 150, || 3).is_empty());
    assert_eq!(cache.total_bytes(), 450);

    // Touch k1 so k2 and k3 are the oldest entries.
    assert_eq!(cache.get(&k1), Some(1));

    // Inserting a 350-byte stage requires evicting both k2 and k3 (150 + 350 == 500).
    let evicted = cache.insert_if_gen(k4, g, 350, || 4);
    assert_eq!(evicted, vec![2, 3]);
    assert_eq!(cache.len(), 2);
    assert_eq!(cache.total_bytes(), 500);
    assert_eq!(cache.get(&k1), Some(1));
    assert_eq!(cache.get(&k4), Some(4));

    // A single stage exceeding max_bytes is skipped without evicting warm entries.
    let mut called = false;
    assert!(cache
        .insert_if_gen(k_huge, g, 501, || {
            called = true;
            999
        })
        .is_empty());
    assert!(!called);
    assert_eq!(cache.len(), 2);
    assert_eq!(cache.total_bytes(), 500);
}

#[test]
fn clear_drains_for_off_lock_drop_and_rejects_stale_inflight_insert() {
    let mut cache: ShaderStageCache<u32> = ShaderStageCache::new();
    let k1 = sample_key("a", 0, Some("vs"), &[], ShaderRuntimeChecks::checked(), false, None, None, false);
    let k2 = sample_key("b", 1, Some("fs"), &[], ShaderRuntimeChecks::checked(), false, None, None, false);

    let gen0 = cache.generation();
    assert!(cache.insert_if_gen(k1, gen0, 4096, || 1).is_empty());
    assert_eq!(cache.total_bytes(), 4096);

    // Another thread started compiling k2 at gen0 before rest cleared the cache.
    let mut drained = cache.clear();
    drained.sort_unstable();
    assert_eq!(drained, vec![1]);
    assert!(cache.is_empty());
    assert_eq!(cache.total_bytes(), 0);
    assert_ne!(cache.generation(), gen0);

    // Stale off-lock compile from gen0 must not reinstall into cleared cache.
    let mut called = false;
    assert!(cache
        .insert_if_gen(k2, gen0, 2048, || {
            called = true;
            2
        })
        .is_empty());
    assert!(!called);
    assert!(cache.is_empty());
    assert_eq!(cache.total_bytes(), 0);

    // Fresh compile at new generation caches normally.
    let gen1 = cache.generation();
    assert!(cache.insert_if_gen(k2, gen1, 2048, || 2).is_empty());
    assert_eq!(cache.total_bytes(), 2048);
    assert_eq!(cache.get(&k2), Some(2));
}
