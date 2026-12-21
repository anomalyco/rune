//! Unit tests for split Vulkan pipeline caches (`vku-*.bin` uber/fill vs `vk-*.bin` auxiliary):
//! independent build-time shader fingerprints, prefix-disjoint filenames, and cross-tier
//! preservation under both `PrunePolicy::Private` (Android) and `PrunePolicy::Shared` (Linux).

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::uber_wgsl::{
    CLASSIC_BLAKE3, WINDFOIL_BLAKE3, vulkan_shader_fingerprint, vulkan_uber_shader_fingerprint,
};

use super::{
    CacheKeyInput, HEADER_LEN, MAGIC, PrunePolicy, VULKAN_FILE_PREFIX, VULKAN_UBER_FILE_PREFIX,
    VulkanCacheTier, cache_file_path_in_dir_with_prefix, cache_filename_with_prefix,
    compute_cache_key, read_cache_file, write_cache_file_atomic_in_dir_with_prefix,
};

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "rune-vk-split-test-{label}-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed),
        ));
        drop(fs::remove_dir_all(&dir));
        fs::create_dir_all(&dir).expect("create temp dir");
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        drop(fs::remove_dir_all(&self.0));
    }
}

fn key_for_fingerprint(shader_fingerprint: &str) -> [u8; 32] {
    compute_cache_key(&CacheKeyInput {
        vendor: 0x5143,
        device: 0x0704_0001,
        name: "Adreno (TM) 740",
        driver: "Qualcomm Technologies Inc. Adreno Vulkan Driver",
        driver_info: "0512.0",
        api_version: (1 << 22) | (3 << 12),
        driver_version: 0x0512_0000,
        pipeline_cache_uuid: [7u8; 16],
        ptr_width: 8,
        shader_fingerprint,
        app_id: None,
    })
}

#[test]
fn uber_and_auxiliary_shader_fingerprints_are_valid_independent_digests() {
    let uber_fp = vulkan_uber_shader_fingerprint();
    let aux_fp = vulkan_shader_fingerprint();

    assert_eq!(uber_fp.len(), 64, "uber fingerprint must be 64-char BLAKE3 hex");
    assert_eq!(aux_fp.len(), 64, "auxiliary fingerprint must be 64-char BLAKE3 hex");
    assert!(uber_fp.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')));
    assert!(aux_fp.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')));
    assert_ne!(
        uber_fp, aux_fp,
        "uber fingerprint (Classic + Windfoil) and auxiliary fingerprint (14 shaders) must differ",
    );

    // Verify `vulkan_uber_shader_fingerprint` hashes strictly `[CLASSIC_BLAKE3, WINDFOIL_BLAKE3]`
    // with 8-byte little-endian length prefixes so auxiliary shader edits never invalidate `vku-`.
    let mut expected = rune_core::blake3::Hasher::new();
    for part in [CLASSIC_BLAKE3, WINDFOIL_BLAKE3] {
        expected.update(&(part.len() as u64).to_le_bytes());
        expected.update(part.as_bytes());
    }
    assert_eq!(uber_fp, expected.finalize().to_hex().as_str());

    // Distinct tier fingerprints produce distinct cache keys even on the exact same adapter.
    assert_ne!(key_for_fingerprint(&uber_fp), key_for_fingerprint(&aux_fp));
}

#[test]
fn uber_and_auxiliary_file_prefixes_are_strictly_prefix_disjoint() {
    assert_eq!(VULKAN_UBER_FILE_PREFIX, "vku-");
    assert_eq!(VULKAN_FILE_PREFIX, "vk-");
    assert_eq!(VulkanCacheTier::Uber.file_prefix(), VULKAN_UBER_FILE_PREFIX);
    assert_eq!(VulkanCacheTier::Auxiliary.file_prefix(), VULKAN_FILE_PREFIX);
    assert!(
        !VULKAN_UBER_FILE_PREFIX.starts_with(VULKAN_FILE_PREFIX),
        "vku- must never share the vk- prefix or PrunePolicy::Private would delete uber caches",
    );
    assert!(!VULKAN_FILE_PREFIX.starts_with(VULKAN_UBER_FILE_PREFIX));

    let k = [0xABu8; 32];
    let uber_name = cache_filename_with_prefix(VulkanCacheTier::Uber.file_prefix(), &k);
    let aux_name = cache_filename_with_prefix(VulkanCacheTier::Auxiliary.file_prefix(), &k);
    assert!(uber_name.starts_with("vku-") && uber_name.ends_with(".bin"));
    assert!(aux_name.starts_with("vk-") && aux_name.ends_with(".bin"));
    assert!(!uber_name.starts_with("vk-"));
    assert!(!aux_name.starts_with("vku-"));
}

#[test]
fn private_prune_policy_preserves_other_tier_bins_and_foreign_tmps() {
    let dir = TempDir::new("private-isolation");
    let uber_old = key_for_fingerprint("uber-v1");
    let uber_new = key_for_fingerprint("uber-v2");
    let aux_old = key_for_fingerprint("aux-v1");
    let aux_new = key_for_fingerprint("aux-v2");

    let uber_old_path = write_cache_file_atomic_in_dir_with_prefix(
        dir.path(),
        VULKAN_UBER_FILE_PREFIX,
        &uber_old,
        b"uber-payload-v1",
        PrunePolicy::Private,
    )
    .expect("write initial uber cache");
    let aux_old_path = write_cache_file_atomic_in_dir_with_prefix(
        dir.path(),
        VULKAN_FILE_PREFIX,
        &aux_old,
        b"aux-payload-v1",
        PrunePolicy::Private,
    )
    .expect("write initial aux cache");

    // Seed foreign-PID temp files for both tiers to confirm tmp pruning is also prefix-scoped.
    let foreign_pid = std::process::id().wrapping_add(1).max(1);
    let uber_tmp = dir.path().join(format!("vku-0123456789abcdef-{foreign_pid}-0.tmp"));
    let aux_tmp = dir.path().join(format!("vk-0123456789abcdef-{foreign_pid}-0.tmp"));
    fs::write(&uber_tmp, b"partial-uber").expect("write foreign uber tmp");
    fs::write(&aux_tmp, b"partial-aux").expect("write foreign aux tmp");

    // Rotating `vk-*.bin` under `PrunePolicy::Private` prunes stale `vk-*` files only and keeps
    // `vku-*` completely intact.
    let aux_new_path = write_cache_file_atomic_in_dir_with_prefix(
        dir.path(),
        VULKAN_FILE_PREFIX,
        &aux_new,
        b"aux-payload-v2",
        PrunePolicy::Private,
    )
    .expect("rotate aux cache");
    assert!(!aux_old_path.exists(), "stale vk-*.bin must be pruned");
    assert!(!aux_tmp.exists(), "foreign vk-*.tmp must be pruned");
    assert!(aux_new_path.exists(), "new vk-*.bin must exist");
    assert!(uber_old_path.exists(), "vku-*.bin must survive vk-*.bin private prune");
    assert!(uber_tmp.exists(), "vku-*.tmp must survive vk-*.bin private prune");
    assert_eq!(
        read_cache_file(&uber_old_path, &uber_old).expect("uber cache intact").0,
        b"uber-payload-v1",
    );

    // Conversely, rotating `vku-*.bin` under `PrunePolicy::Private` prunes stale `vku-*` files
    // only and preserves `vk-*.bin`.
    let uber_new_path = write_cache_file_atomic_in_dir_with_prefix(
        dir.path(),
        VULKAN_UBER_FILE_PREFIX,
        &uber_new,
        b"uber-payload-v2",
        PrunePolicy::Private,
    )
    .expect("rotate uber cache");
    assert!(!uber_old_path.exists(), "stale vku-*.bin must be pruned");
    assert!(!uber_tmp.exists(), "foreign vku-*.tmp must be pruned");
    assert!(uber_new_path.exists(), "new vku-*.bin must exist");
    assert!(aux_new_path.exists(), "vk-*.bin must survive vku-*.bin private prune");
    assert_eq!(
        read_cache_file(&aux_new_path, &aux_new).expect("aux cache intact").0,
        b"aux-payload-v2",
    );
}

#[test]
fn shared_prune_policy_keeps_uber_and_aux_quotas_independent() {
    let dir = TempDir::new("shared-isolation");
    let uber_key = key_for_fingerprint("shared-uber");
    let aux_a = key_for_fingerprint("shared-aux-a");
    let aux_b = key_for_fingerprint("shared-aux-b");

    let uber_path = write_cache_file_atomic_in_dir_with_prefix(
        dir.path(),
        VULKAN_UBER_FILE_PREFIX,
        &uber_key,
        b"uber-shared",
        PrunePolicy::Shared { max_bins: 1 },
    )
    .expect("write shared uber");
    let aux_a_path = write_cache_file_atomic_in_dir_with_prefix(
        dir.path(),
        VULKAN_FILE_PREFIX,
        &aux_a,
        b"aux-shared-a",
        PrunePolicy::Shared { max_bins: 1 },
    )
    .expect("write shared aux a");
    let aux_b_path = write_cache_file_atomic_in_dir_with_prefix(
        dir.path(),
        VULKAN_FILE_PREFIX,
        &aux_b,
        b"aux-shared-b",
        PrunePolicy::Shared { max_bins: 1 },
    )
    .expect("write shared aux b");

    assert!(!aux_a_path.exists(), "max_bins=1 must evict older sibling vk-*.bin");
    assert!(aux_b_path.exists(), "latest vk-*.bin must remain");
    assert_eq!(
        uber_path,
        cache_file_path_in_dir_with_prefix(dir.path(), VULKAN_UBER_FILE_PREFIX, &uber_key),
    );
    assert!(uber_path.exists(), "vk-*.bin shared quota must never evict vku-*.bin");
}

#[test]
fn read_cache_file_strips_header_in_place_and_rejects_empty_or_mismatched_lengths() {
    let dir = TempDir::new("inplace");
    let empty_key = [0x55; 32];

    // Empty file and header-only RUNEVPC1 envelope are both rejected by `decode_cache`.
    let empty_file = dir.path().join("vk-empty-file.bin");
    fs::write(&empty_file, b"").expect("write empty file");
    assert!(read_cache_file(&empty_file, &empty_key).is_none());

    let mut empty_env = [0u8; HEADER_LEN];
    empty_env[..8].copy_from_slice(&MAGIC);
    empty_env[8..40].copy_from_slice(&empty_key);
    empty_env[40..48].copy_from_slice(&0u64.to_le_bytes());
    empty_env[48..80].copy_from_slice(rune_core::blake3::hash(b"").as_bytes());
    let empty_payload_file = dir.path().join("vk-empty-payload.bin");
    fs::write(&empty_payload_file, empty_env).expect("write header-only envelope");
    assert!(read_cache_file(&empty_payload_file, &empty_key).is_none());

    // Non-empty payloads shorter than, equal to, and larger than `HEADER_LEN` (overlapping shift).
    for (idx, len) in [1usize, 17, HEADER_LEN, 4096 + 13].into_iter().enumerate() {
        let key = [0x55u8.wrapping_add(idx as u8); 32];
        let expected: Vec<u8> = (0..len)
            .map(|i| ((i.wrapping_mul(31).wrapping_add(idx * 17)) & 0xff) as u8)
            .collect();
        let path = write_cache_file_atomic_in_dir_with_prefix(
            dir.path(),
            VULKAN_FILE_PREFIX,
            &key,
            &expected,
            PrunePolicy::Shared { max_bins: 4 },
        )
        .expect("write payload");
        let (payload, hash) = read_cache_file(&path, &key).expect("read payload");
        assert_eq!(payload, expected, "payload mismatch for len={len}");
        assert_eq!(hash, *rune_core::blake3::hash(&expected).as_bytes());
        assert!(
            payload.capacity() >= HEADER_LEN + len,
            "expected in-place header drain keeping capacity >= {}, got {} for len={len}",
            HEADER_LEN + len,
            payload.capacity(),
        );

        let mut with_trailing = fs::read(&path).expect("read raw envelope");
        with_trailing.push(0);
        let trailing_path = dir.path().join(format!("vk-trailing-{len}.bin"));
        fs::write(&trailing_path, &with_trailing).expect("write trailing");
        assert!(read_cache_file(&trailing_path, &key).is_none());

        let trunc_path = dir.path().join(format!("vk-trunc-{len}.bin"));
        fs::write(&trunc_path, &with_trailing[..HEADER_LEN + len - 1]).expect("write trunc");
        assert!(read_cache_file(&trunc_path, &key).is_none());
    }

    // `drain(..HEADER_LEN)` preserves the allocation pointer for empty and non-empty payloads.
    for payload_len in [0usize, 1, HEADER_LEN * 2 + 7] {
        let mut buf = vec![0xAAu8; HEADER_LEN + payload_len];
        let orig_ptr = buf.as_ptr();
        let orig_cap = buf.capacity();
        buf.drain(..HEADER_LEN);
        assert_eq!(buf.len(), payload_len);
        assert_eq!(buf.as_ptr(), orig_ptr);
        assert_eq!(buf.capacity(), orig_cap);
    }
}
