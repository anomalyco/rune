use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, UNIX_EPOCH};

use super::{
    ANDROID_CACHE_SUBDIR, CacheKeyInput, CacheRejectReason, DiskCacheEffect, DiskCacheEvent,
    DiskCacheState, FlushActivity, HEADER_LEN, LINUX_CACHE_APP_DIR, LINUX_CACHE_SUBDIR,
    LINUX_MAX_CACHE_FILES, MAGIC, MAX_CACHE_BYTES, PrunePolicy, SaveCoordinator, TMP_ORPHAN_AGE,
    app_identity_from_exe_path, cache_file_path_in_dir, cache_filename, compute_cache_key,
    decode_cache, encode_cache, env_allows_cache, is_expired_orphan_tmp, read_cache_file,
    resolve_linux_cache_dir, step_disk_cache, sync_cache_payload, validate_cache_dir,
    write_cache_file_atomic_in_dir,
};

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "rune-vk-pc-test-{tag}-{}-{id}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).expect("create temp test dir");
        Self(dir)
    }

    fn path(&self) -> &std::path::Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        drop(fs::remove_dir_all(&self.0));
    }
}

fn sample_key_input() -> CacheKeyInput<'static> {
    CacheKeyInput {
        vendor: 0x10de,
        device: 0x2684,
        name: "NVIDIA GeForce RTX 4090",
        driver: "NVIDIA",
        driver_info: "570.124.04",
        api_version: (1 << 22) | (3 << 12),
        driver_version: 0x8e87_c040,
        pipeline_cache_uuid: [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16],
        ptr_width: 8,
        shader_fingerprint: "deadbeef01234567",
        app_id: None,
    }
}

#[test]
fn resolve_linux_cache_dir_prefers_valid_xdg_cache_home_and_falls_back_to_home() {
    let base = std::env::temp_dir();
    let xdg = base.join("custom-xdg-cache");
    let home = base.join("sample-home");
    let xdg_str = xdg.to_str().expect("utf8 xdg path");
    let home_str = home.to_str().expect("utf8 home path");

    let expected_xdg = xdg.join(LINUX_CACHE_APP_DIR).join(LINUX_CACHE_SUBDIR);
    let expected_home = home.join(".cache").join(LINUX_CACHE_APP_DIR).join(LINUX_CACHE_SUBDIR);

    // Valid absolute XDG_CACHE_HOME wins over HOME.
    assert_eq!(resolve_linux_cache_dir(Some(xdg_str), Some(home_str)), Some(expected_xdg.clone()));
    assert_eq!(resolve_linux_cache_dir(Some(xdg_str), None), Some(expected_xdg));

    // Unset, empty, relative, or NUL-containing XDG_CACHE_HOME falls back to $HOME/.cache.
    assert_eq!(resolve_linux_cache_dir(None, Some(home_str)), Some(expected_home.clone()));
    assert_eq!(resolve_linux_cache_dir(Some(""), Some(home_str)), Some(expected_home.clone()));
    assert_eq!(
        resolve_linux_cache_dir(Some("relative/cache"), Some(home_str)),
        Some(expected_home.clone())
    );
    assert_eq!(
        resolve_linux_cache_dir(Some(".cache"), Some(home_str)),
        Some(expected_home.clone())
    );
    let bad_xdg = format!("{xdg_str}\0tail");
    assert_eq!(resolve_linux_cache_dir(Some(&bad_xdg), Some(home_str)), Some(expected_home));

    // Both missing or invalid yield None (in-memory cache without disk I/O).
    assert_eq!(resolve_linux_cache_dir(None, None), None);
    assert_eq!(resolve_linux_cache_dir(Some(""), Some("")), None);
    assert_eq!(resolve_linux_cache_dir(Some("rel/xdg"), Some("rel/home")), None);
    let bad_home = format!("{home_str}\0tail");
    assert_eq!(resolve_linux_cache_dir(None, Some(&bad_home)), None);
}

#[test]
fn cache_key_changes_for_every_identity_field_and_resists_boundary_collisions() {
    let base = sample_key_input();
    let base_key = compute_cache_key(&base);
    assert_eq!(base_key, compute_cache_key(&base), "key must be deterministic");

    assert_ne!(base_key, compute_cache_key(&CacheKeyInput { vendor: 0x1002, ..base }));
    assert_ne!(base_key, compute_cache_key(&CacheKeyInput { device: 0x744c, ..base }));
    assert_ne!(base_key, compute_cache_key(&CacheKeyInput { name: "llvmpipe", ..base }));
    assert_ne!(base_key, compute_cache_key(&CacheKeyInput { driver: "radv", ..base }));
    assert_ne!(base_key, compute_cache_key(&CacheKeyInput { driver_info: "Mesa 25.0.1", ..base }));
    assert_ne!(base_key, compute_cache_key(&CacheKeyInput { api_version: 1 << 22, ..base }));
    assert_ne!(base_key, compute_cache_key(&CacheKeyInput { driver_version: 0x8e87_c041, ..base }));
    let mut uuid2 = base.pipeline_cache_uuid;
    uuid2[15] ^= 0x01;
    assert_ne!(base_key, compute_cache_key(&CacheKeyInput { pipeline_cache_uuid: uuid2, ..base }));
    assert_ne!(base_key, compute_cache_key(&CacheKeyInput { ptr_width: 4, ..base }));
    assert_ne!(
        base_key,
        compute_cache_key(&CacheKeyInput { shader_fingerprint: "cafebabe89abcdef", ..base })
    );

    // Length-prefixed string fields prevent ("ab", "c") == ("a", "bc") collisions.
    let split_a = compute_cache_key(&CacheKeyInput { driver: "ab", driver_info: "c", ..base });
    let split_b = compute_cache_key(&CacheKeyInput { driver: "a", driver_info: "bc", ..base });
    assert_ne!(split_a, split_b);
}

#[test]
fn cache_filename_is_deterministic_lowercase_hex_with_vk_prefix() {
    let key = compute_cache_key(&sample_key_input());
    let name = cache_filename(&key);
    assert!(name.starts_with("vk-"), "expected vk- prefix, got {name}");
    assert!(name.ends_with(".bin"), "expected .bin suffix, got {name}");
    assert_eq!(name.len(), 3 + 16 + 4);
    let hex = &name[3..19];
    assert!(hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')));
    assert_eq!(name, cache_filename(&key));
}

#[test]
fn encode_decode_round_trip_and_bounds() {
    let key = compute_cache_key(&sample_key_input());
    assert!(encode_cache(&key, &[]).is_none(), "empty payload must be rejected");
    let oversized = vec![0x5au8; MAX_CACHE_BYTES + 1];
    assert!(encode_cache(&key, &oversized).is_none(), "oversized payload must be rejected");

    let payload = b"WGPUPLCH\x01\x00\x00\x00sample-vulkan-pipeline-cache-bytes";
    let encoded = encode_cache(&key, payload).expect("valid payload encodes");
    assert_eq!(encoded.len(), HEADER_LEN + payload.len());
    assert_eq!(&encoded[0..8], &MAGIC);

    let (decoded, hash) = decode_cache(&encoded, &key).expect("encoded payload decodes");
    assert_eq!(decoded, payload);
    assert_eq!(hash, *blake3::hash(payload).as_bytes());
}

#[test]
fn decode_rejects_version_mismatches_corrupt_truncated_trailing_and_mismatched_headers() {
    let key = compute_cache_key(&sample_key_input());
    let other_key = compute_cache_key(&CacheKeyInput { driver_version: 99, ..sample_key_input() });
    let payload = b"vulkan-driver-cache-blob-1234";
    let valid = encode_cache(&key, payload).expect("encode");

    assert_eq!(decode_cache(&[], &key), Err(CacheRejectReason::TooSmall));
    assert_eq!(decode_cache(&valid[..HEADER_LEN - 1], &key), Err(CacheRejectReason::TooSmall));
    assert_eq!(decode_cache(&vec![0u8; HEADER_LEN], &key), Err(CacheRejectReason::BadMagic));

    // Older and newer envelope version suffixes must be rejected before touching the driver.
    for ver in [b'0', b'2', b'9'] {
        let mut bad_ver = valid.clone();
        bad_ver[7] = ver;
        assert_eq!(decode_cache(&bad_ver, &key), Err(CacheRejectReason::BadMagic));
    }

    assert_eq!(decode_cache(&valid, &other_key), Err(CacheRejectReason::KeyMismatch));
    let mut flipped_key = valid.clone();
    flipped_key[8] ^= 0x01;
    assert_eq!(decode_cache(&flipped_key, &key), Err(CacheRejectReason::KeyMismatch));

    let mut zero_len = valid.clone();
    zero_len[40..48].copy_from_slice(&0u64.to_le_bytes());
    assert_eq!(decode_cache(&zero_len, &key), Err(CacheRejectReason::EmptyPayload));

    let mut huge_len = valid.clone();
    huge_len[40..48].copy_from_slice(&((MAX_CACHE_BYTES as u64) + 1).to_le_bytes());
    assert_eq!(decode_cache(&huge_len, &key), Err(CacheRejectReason::TooLarge));

    assert_eq!(decode_cache(&valid[..HEADER_LEN], &key), Err(CacheRejectReason::LengthMismatch));
    let truncated = &valid[..valid.len() - 1];
    assert_eq!(decode_cache(truncated, &key), Err(CacheRejectReason::LengthMismatch));

    let mut trailing = valid.clone();
    trailing.push(0x00);
    assert_eq!(decode_cache(&trailing, &key), Err(CacheRejectReason::LengthMismatch));

    let mut bad_checksum = valid.clone();
    bad_checksum[48] ^= 0x01;
    assert_eq!(decode_cache(&bad_checksum, &key), Err(CacheRejectReason::ChecksumMismatch));

    let mut bitflip = valid.clone();
    let last = bitflip.len() - 1;
    bitflip[last] ^= 0x80;
    assert_eq!(decode_cache(&bitflip, &key), Err(CacheRejectReason::ChecksumMismatch));
}

#[test]
fn atomic_write_and_read_round_trip_replaces_existing_and_leaves_no_temp_files() {
    let tmp = TempDir::new("roundtrip");
    let cache_dir = tmp.path().join(LINUX_CACHE_APP_DIR).join(LINUX_CACHE_SUBDIR);
    let key = compute_cache_key(&sample_key_input());
    let policy = PrunePolicy::Shared { max_bins: LINUX_MAX_CACHE_FILES };

    let first = b"initial-uber-pipeline-cache";
    let path1 = write_cache_file_atomic_in_dir(&cache_dir, &key, first, policy).expect("first write");
    assert_eq!(path1, cache_file_path_in_dir(&cache_dir, &key));
    let (read1, hash1) = read_cache_file(&path1, &key).expect("first read");
    assert_eq!(read1, first);
    assert_eq!(hash1, *blake3::hash(first).as_bytes());

    let second = b"updated-uber-plus-blur-pipeline-cache-longer";
    let path2 = write_cache_file_atomic_in_dir(&cache_dir, &key, second, policy).expect("second write");
    assert_eq!(path2, path1);
    let (read2, hash2) = read_cache_file(&path2, &key).expect("second read");
    assert_eq!(read2, second);
    assert_eq!(hash2, *blake3::hash(second).as_bytes());

    let entries: Vec<String> = fs::read_dir(&cache_dir)
        .expect("read cache dir")
        .map(|e| e.expect("entry").file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(entries, vec![cache_filename(&key)], "no leftover .tmp files allowed");
}

#[test]
fn read_cache_file_gracefully_returns_none_for_invalid_files() {
    let tmp = TempDir::new("invalid");
    let cache_dir = tmp.path().join(ANDROID_CACHE_SUBDIR);
    let key = compute_cache_key(&sample_key_input());
    let path = cache_file_path_in_dir(&cache_dir, &key);
    assert!(read_cache_file(&path, &key).is_none(), "missing file");

    fs::create_dir_all(&cache_dir).expect("mkdir");

    // Empty file.
    fs::write(&path, b"").expect("write empty");
    assert!(read_cache_file(&path, &key).is_none(), "empty file");

    // Corrupt bytes.
    fs::write(&path, b"not-a-valid-cache").expect("write corrupt");
    assert!(read_cache_file(&path, &key).is_none(), "corrupt file");

    // Valid envelope for a different driver version.
    let old_key = compute_cache_key(&CacheKeyInput { driver_version: 1, ..sample_key_input() });
    let stale = encode_cache(&old_key, b"stale-driver-blob").expect("encode stale");
    fs::write(&path, &stale).expect("write stale");
    assert!(read_cache_file(&path, &key).is_none(), "stale driver key file");

    // Truncated valid envelope.
    let valid = encode_cache(&key, b"abcdef").expect("encode");
    fs::write(&path, &valid[..HEADER_LEN + 2]).expect("write truncated");
    assert!(read_cache_file(&path, &key).is_none(), "truncated file");

    // Single-bit payload corruption on disk.
    let mut corrupt = valid.clone();
    corrupt[HEADER_LEN] ^= 0x01;
    fs::write(&path, &corrupt).expect("write bitflip");
    assert!(read_cache_file(&path, &key).is_none(), "bitflipped payload file");

    // Oversized file rejected before allocation exceeds MAX_CACHE_BYTES.
    let oversized_len = (HEADER_LEN + MAX_CACHE_BYTES + 1) as u64;
    let file = fs::File::create(&path).expect("create oversized");
    file.set_len(oversized_len).expect("set_len oversized");
    drop(file);
    assert!(read_cache_file(&path, &key).is_none(), "oversized file");

    // Directory at cache file path is rejected.
    fs::remove_file(&path).expect("remove oversized");
    fs::create_dir(&path).expect("create dir at cache path");
    assert!(read_cache_file(&path, &key).is_none(), "directory must be rejected");
}

#[cfg(unix)]
#[test]
fn read_cache_file_rejects_symlink_on_unix() {
    let tmp = TempDir::new("symlink");
    let cache_dir = tmp.path().join(LINUX_CACHE_SUBDIR);
    let key = compute_cache_key(&sample_key_input());
    let target = tmp.path().join("real-cache.bin");
    let valid = encode_cache(&key, b"valid-payload").expect("encode");
    fs::write(&target, &valid).expect("write target");
    fs::create_dir_all(&cache_dir).expect("mkdir");
    let link = cache_file_path_in_dir(&cache_dir, &key);
    std::os::unix::fs::symlink(&target, &link).expect("create symlink");
    assert!(read_cache_file(&link, &key).is_none(), "symlinked cache file must be rejected");
}

#[test]
fn private_prune_removes_stale_vk_bins_and_other_pid_tmp_and_preserves_unrelated_files() {
    let tmp = TempDir::new("prune-private");
    let cache_dir = tmp.path().join(ANDROID_CACHE_SUBDIR);
    let old_key = compute_cache_key(&CacheKeyInput { shader_fingerprint: "old", ..sample_key_input() });
    let new_key = compute_cache_key(&CacheKeyInput { shader_fingerprint: "new", ..sample_key_input() });
    assert_ne!(cache_filename(&old_key), cache_filename(&new_key));

    let old_path = write_cache_file_atomic_in_dir(&cache_dir, &old_key, b"old-cache", PrunePolicy::Private)
        .expect("old write");
    let other_pid = std::process::id().wrapping_add(1).max(1);
    let orphan_tmp = cache_dir.join(format!("vk-0123456789abcdef-{other_pid}-0.tmp"));
    let live_tmp = cache_dir.join(format!("vk-0123456789abcdef-{}-999.tmp", std::process::id()));
    let unrelated = cache_dir.join("keep.txt");
    fs::write(&orphan_tmp, b"partial").expect("write orphan tmp");
    fs::write(&live_tmp, b"inflight").expect("write live tmp");
    fs::write(&unrelated, b"keep").expect("write unrelated");

    let new_path = write_cache_file_atomic_in_dir(&cache_dir, &new_key, b"new-cache", PrunePolicy::Private)
        .expect("new write");
    assert!(!old_path.exists(), "stale vk-*.bin must be pruned");
    assert!(!orphan_tmp.exists(), "orphaned vk-*.tmp from another PID must be pruned");
    assert!(live_tmp.exists(), "in-flight vk-*.tmp from current PID must be preserved");
    assert!(new_path.exists(), "new cache file must remain");
    assert!(unrelated.exists(), "unrelated files must not be deleted");
}

#[test]
fn shared_prune_caps_bin_count_and_preserves_recent_sibling_process_tmp() {
    let tmp = TempDir::new("prune-shared");
    let cache_dir = tmp.path().join(LINUX_CACHE_APP_DIR).join(LINUX_CACHE_SUBDIR);
    let policy = PrunePolicy::Shared { max_bins: 3 };
    fs::create_dir_all(&cache_dir).expect("mkdir");

    let other_pid = std::process::id().wrapping_add(1).max(1);
    let fresh_sibling_tmp = cache_dir.join(format!("vk-0123456789abcdef-{other_pid}-0.tmp"));
    let unrelated = cache_dir.join("notes.txt");
    fs::write(&fresh_sibling_tmp, b"inflight-sibling").expect("write fresh sibling tmp");
    fs::write(&unrelated, b"keep").expect("write unrelated");

    let mut last_path = PathBuf::new();
    for i in 0..5u32 {
        let key = compute_cache_key(&CacheKeyInput { driver_version: 100 + i, ..sample_key_input() });
        last_path = write_cache_file_atomic_in_dir(&cache_dir, &key, b"cache-bytes", policy)
            .expect("write shared cache");
    }

    let bins: Vec<String> = fs::read_dir(&cache_dir)
        .expect("read cache dir")
        .filter_map(|e| {
            let name = e.ok()?.file_name().to_string_lossy().into_owned();
            (name.starts_with("vk-") && name.ends_with(".bin")).then_some(name)
        })
        .collect();
    assert_eq!(bins.len(), 3, "shared cache must retain at most max_bins files: {bins:?}");
    assert!(last_path.exists(), "most recently written cache file must always be retained");
    assert!(
        fresh_sibling_tmp.exists(),
        "recent vk-*.tmp from another PID must be preserved in shared cache dir"
    );
    assert!(unrelated.exists(), "unrelated files must not be deleted");

    // Deterministic expiry helper checks.
    let now = UNIX_EPOCH + Duration::from_secs(10_000);
    assert!(!is_expired_orphan_tmp(now - Duration::from_secs(10), now, TMP_ORPHAN_AGE));
    assert!(is_expired_orphan_tmp(now - TMP_ORPHAN_AGE, now, TMP_ORPHAN_AGE));
    assert!(is_expired_orphan_tmp(now - TMP_ORPHAN_AGE - Duration::from_secs(1), now, TMP_ORPHAN_AGE));
    assert!(
        !is_expired_orphan_tmp(now + Duration::from_secs(60), now, TMP_ORPHAN_AGE),
        "future mtime from clock skew must not be treated as expired"
    );
}

#[test]
fn save_coordinator_coalesces_skips_unchanged_and_recovers_on_abort() {
    let h1 = *blake3::hash(b"v1").as_bytes();
    let h2 = *blake3::hash(b"v2").as_bytes();
    let coord = SaveCoordinator::new(Some(h1));

    assert!(!coord.has_pending(), "clean coordinator has no pending work");
    assert!(coord.try_begin_flush().is_none(), "clean coordinator starts idle");
    assert!(!coord.should_write(&h1), "loaded hash skips redundant disk write");
    assert!(coord.should_write(&h2), "new hash triggers write");

    // Multiple rapid dirty marks coalesce into one in-flight flush.
    coord.mark_dirty();
    coord.mark_dirty();
    assert!(coord.has_pending(), "dirty coordinator reports pending work");
    let g1 = coord.try_begin_flush().expect("starts flush");
    assert!(!coord.has_pending(), "in-flight coordinator reports no free flush slot");
    assert!(coord.try_begin_flush().is_none(), "single-flight blocks concurrent flush");

    // Another compile while flushing forces one follow-up iteration.
    coord.mark_dirty();
    let g2 = coord.finish_step(g1, Some(h2)).expect("follow-up gen returned");
    assert_ne!(g1, g2);
    assert!(!coord.should_write(&h2), "persisted hash recorded");

    // No further dirty marks -> flush completes and releases slot.
    assert!(coord.finish_step(g2, Some(h2)).is_none());
    assert!(!coord.has_pending());
    assert!(coord.try_begin_flush().is_none());

    // Abort preserves dirty work so a later flush retries.
    coord.mark_dirty();
    let g3 = coord.try_begin_flush().expect("begins third flush");
    coord.abort_flush();
    assert!(coord.has_pending(), "aborted flush stays pending");
    assert_eq!(coord.try_begin_flush(), Some(g3), "aborted flush stays retryable");
    assert!(coord.finish_step(g3, None).is_none());
}

#[test]
fn validate_cache_dir_rejects_empty_relative_and_embedded_nul() {
    assert!(validate_cache_dir("").is_none());
    assert!(validate_cache_dir("relative/cache").is_none());
    assert!(validate_cache_dir("/data/user/0/app\0/cache").is_none());
    let abs = std::env::temp_dir();
    let abs_str = abs.to_str().expect("utf8 temp dir");
    assert_eq!(validate_cache_dir(abs_str), Some(abs));
}

#[test]
fn env_allows_cache_honors_kill_switch_values() {
    assert!(env_allows_cache(None));
    assert!(env_allows_cache(Some("")));
    assert!(env_allows_cache(Some("   ")));
    assert!(env_allows_cache(Some("1")));
    assert!(env_allows_cache(Some("true")));
    assert!(!env_allows_cache(Some("0")));
    assert!(!env_allows_cache(Some(" 0 ")));
    assert!(!env_allows_cache(Some("false")));
    assert!(!env_allows_cache(Some("FALSE")));
    assert!(!env_allows_cache(Some("off")));
    assert!(!env_allows_cache(Some("no")));
}

#[test]
fn linux_app_identity_separates_distinct_executables_without_altering_android_none_key() {
    assert_eq!(app_identity_from_exe_path(std::path::Path::new("")), None);
    let id_a = app_identity_from_exe_path(std::path::Path::new("/usr/bin/rune-app-a"))
        .expect("non-empty exe path hashes");
    let id_b = app_identity_from_exe_path(std::path::Path::new("/usr/bin/rune-app-b"))
        .expect("non-empty exe path hashes");
    assert_eq!(id_a.len(), 64, "BLAKE3 hex identity");
    assert_ne!(id_a, id_b);

    let base = sample_key_input();
    let android_key = compute_cache_key(&base);
    let linux_a = compute_cache_key(&CacheKeyInput { app_id: Some(&id_a), ..base });
    let linux_b = compute_cache_key(&CacheKeyInput { app_id: Some(&id_b), ..base });
    assert_ne!(android_key, linux_a);
    assert_ne!(linux_a, linux_b);
    assert_ne!(cache_filename(&linux_a), cache_filename(&linux_b));
}

#[test]
fn sync_cache_payload_removes_stale_file_when_blob_exceeds_max_cache_bytes() {
    let tmp = TempDir::new("oversize-reset");
    let cache_dir = tmp.path().join(LINUX_CACHE_APP_DIR).join(LINUX_CACHE_SUBDIR);
    let key = compute_cache_key(&sample_key_input());
    let policy = PrunePolicy::Shared { max_bins: LINUX_MAX_CACHE_FILES };
    let coord = SaveCoordinator::new(None);

    let initial = b"small-initial-vk-cache-blob";
    let h1 = sync_cache_payload(&cache_dir, &key, initial, policy, &coord)
        .expect("initial payload persisted");
    let path = cache_file_path_in_dir(&cache_dir, &key);
    assert!(path.exists(), "initial cache file written");
    let g1 = {
        coord.mark_dirty();
        coord.try_begin_flush().expect("begin")
    };
    assert!(coord.finish_step(g1, Some(h1)).is_none());
    assert!(!coord.should_write(&h1), "hash recorded after save");

    // Once serialized cache exceeds MAX_CACHE_BYTES, stale file is deleted and last_hash cleared.
    let oversized = vec![0xabu8; MAX_CACHE_BYTES + 1];
    assert_eq!(sync_cache_payload(&cache_dir, &key, &oversized, policy, &coord), None);
    assert!(!path.exists(), "stale cache file must be removed when payload exceeds MAX_CACHE_BYTES");
    assert!(coord.should_write(&h1), "cleared last_hash allows fresh write after oversize reset");
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct NonDefaultHandle(u32);

#[test]
fn disk_cache_state_drops_after_quiet_flush_and_reloads_lazily() {
    let mut state: DiskCacheState<NonDefaultHandle> = DiskCacheState::default();
    assert_eq!(state.cache(), None);

    // Acquiring while unloaded signals caller to reload from disk outside the lock.
    let acq = step_disk_cache(&mut state, DiskCacheEvent::Acquire);
    assert_eq!(acq, DiskCacheEffect { handle: None, drop_handle: None, changed: false });
    assert_eq!(state, DiskCacheState::Unloaded);

    // Marking dirty while unloaded is ignored so no futile flush thread spawns.
    assert!(!step_disk_cache(&mut state, DiskCacheEvent::MarkDirty).changed);
    assert_eq!(state, DiskCacheState::Unloaded);

    let h10 = NonDefaultHandle(10);
    let h20 = NonDefaultHandle(20);
    let h99 = NonDefaultHandle(99);

    // Installing a lazily loaded handle moves Unloaded -> LoadedClean.
    let inst = step_disk_cache(&mut state, DiskCacheEvent::Install(h10));
    assert_eq!(inst, DiskCacheEffect { handle: Some(h10), drop_handle: None, changed: true });
    assert_eq!(state, DiskCacheState::LoadedClean { cache: h10 });

    // A racing Install keeps the winner and returns the duplicate to drop outside the lock.
    let raced = step_disk_cache(&mut state, DiskCacheEvent::Install(h99));
    assert_eq!(raced, DiskCacheEffect { handle: Some(h10), drop_handle: Some(h99), changed: false });
    assert_eq!(state, DiskCacheState::LoadedClean { cache: h10 });

    // BeginFlush rejects clean caches.
    assert!(!step_disk_cache(&mut state, DiskCacheEvent::BeginFlush).changed);

    // Compile -> dirty -> begin flush -> quiet finish returns handle to drop and unloads.
    assert!(step_disk_cache(&mut state, DiskCacheEvent::MarkDirty).changed);
    assert_eq!(state, DiskCacheState::LoadedDirty { cache: h10 });
    assert!(step_disk_cache(&mut state, DiskCacheEvent::BeginFlush).changed);
    assert_eq!(state, DiskCacheState::Flushing { cache: h10, activity: FlushActivity::Quiet });
    let done = step_disk_cache(&mut state, DiskCacheEvent::FinishFlush);
    assert_eq!(done, DiskCacheEffect { handle: None, drop_handle: Some(h10), changed: true });
    assert_eq!(state, DiskCacheState::Unloaded);

    // Later pipeline family lazily installs a new handle from vk-*.bin.
    let reload = step_disk_cache(&mut state, DiskCacheEvent::Install(h20));
    assert_eq!(reload, DiskCacheEffect { handle: Some(h20), drop_handle: None, changed: true });
    assert_eq!(state.cache(), Some(&h20));
}

#[test]
fn disk_cache_state_retains_handle_across_mid_flush_acquire_dirty_and_abort() {
    let mut state: DiskCacheState<u32> = DiskCacheState::LoadedDirty { cache: 1 };
    assert!(step_disk_cache(&mut state, DiskCacheEvent::BeginFlush).changed);

    // Acquire mid-flush marks Reacquired so FinishFlush keeps the handle resident (no lost compile).
    let borrowed = step_disk_cache(&mut state, DiskCacheEvent::Acquire);
    assert_eq!(borrowed, DiskCacheEffect { handle: Some(1), drop_handle: None, changed: false });
    assert_eq!(state, DiskCacheState::Flushing { cache: 1, activity: FlushActivity::Reacquired });
    let keep = step_disk_cache(&mut state, DiskCacheEvent::FinishFlush);
    assert_eq!(keep, DiskCacheEffect { handle: None, drop_handle: None, changed: false });
    assert_eq!(state, DiskCacheState::LoadedClean { cache: 1 });

    // Dirty followed by another Acquire mid-flush preserves Reacquired across ContinueFlush.
    assert!(step_disk_cache(&mut state, DiskCacheEvent::MarkDirty).changed);
    assert!(step_disk_cache(&mut state, DiskCacheEvent::BeginFlush).changed);
    assert!(step_disk_cache(&mut state, DiskCacheEvent::MarkDirty).changed);
    assert_eq!(state, DiskCacheState::Flushing { cache: 1, activity: FlushActivity::Dirty });
    assert_eq!(step_disk_cache(&mut state, DiskCacheEvent::Acquire).handle, Some(1));
    assert_eq!(
        state,
        DiskCacheState::Flushing { cache: 1, activity: FlushActivity::DirtyAndReacquired }
    );
    assert!(step_disk_cache(&mut state, DiskCacheEvent::ContinueFlush).changed);
    assert_eq!(state, DiskCacheState::Flushing { cache: 1, activity: FlushActivity::Reacquired });

    // AbortFlush rolls back to LoadedDirty without dropping the live handle.
    assert!(step_disk_cache(&mut state, DiskCacheEvent::AbortFlush).changed);
    assert_eq!(state, DiskCacheState::LoadedDirty { cache: 1 });

    // SaveCoordinator::set_last_hash updates on-disk hash after reload (or clears when file gone).
    let coord = SaveCoordinator::new(None);
    let h = *blake3::hash(b"reloaded").as_bytes();
    coord.set_last_hash(Some(h));
    assert!(!coord.should_write(&h));
    coord.set_last_hash(None);
    assert!(coord.should_write(&h));
}
