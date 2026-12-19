use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, UNIX_EPOCH};

use super::{
    ANDROID_CACHE_SUBDIR, CacheKeyInput, CacheRejectReason, HEADER_LEN, LINUX_CACHE_APP_DIR,
    LINUX_CACHE_SUBDIR, LINUX_MAX_CACHE_FILES, MAGIC, MAX_CACHE_BYTES, PrunePolicy,
    SaveCoordinator, TMP_ORPHAN_AGE, app_identity_from_exe_path, cache_file_path_in_dir,
    cache_filename, compute_cache_key, decode_cache, encode_cache, env_allows_cache,
    is_expired_orphan_tmp, read_cache_file, resolve_linux_cache_dir, sync_cache_payload,
    validate_cache_dir, write_cache_file_atomic_in_dir,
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
    assert_eq!(hash, *rune_core::blake3::hash(payload).as_bytes());
}

#[test]
fn decode_rejects_version_mismatches_corrupt_truncated_trailing_and_mismatched_headers() {
    let key = compute_cache_key(&sample_key_input());
    let other_key = compute_cache_key(&CacheKeyInput { driver_version: 99, ..sample_key_input() });
    let payload = b"vulkan-driver-cache-blob-1234";
    let valid = encode_cache(&key, payload).expect("encode");

    assert_eq!(decode_cache(&[], &key), Err(CacheRejectReason::TooSmall));
    assert_eq!(decode_cache(&valid[..HEADER_LEN - 1], &key), Err(CacheRejectReason::TooSmall));
    assert_eq!(decode_cache(&[0u8; HEADER_LEN], &key), Err(CacheRejectReason::BadMagic));

    // Older and newer envelope version suffixes must be rejected before touching the driver.
    for ver in *b"029" {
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
    assert_eq!(hash1, *rune_core::blake3::hash(first).as_bytes());

    let second = b"updated-uber-plus-blur-pipeline-cache-longer";
    let path2 = write_cache_file_atomic_in_dir(&cache_dir, &key, second, policy).expect("second write");
    assert_eq!(path2, path1);
    let (read2, hash2) = read_cache_file(&path2, &key).expect("second read");
    assert_eq!(read2, second);
    assert_eq!(hash2, *rune_core::blake3::hash(second).as_bytes());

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
    let h1 = *rune_core::blake3::hash(b"v1").as_bytes();
    let h2 = *rune_core::blake3::hash(b"v2").as_bytes();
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

    use super::SyncOutcome;

    let initial = b"small-initial-vk-cache-blob";
    let SyncOutcome::Persisted { hash: h1, wrote_disk: true } =
        sync_cache_payload(&cache_dir, &key, initial, policy, &coord)
    else {
        panic!("initial payload must persist to disk");
    };
    let path = cache_file_path_in_dir(&cache_dir, &key);
    assert!(path.exists(), "initial cache file written");
    let g1 = {
        coord.mark_dirty();
        coord.try_begin_flush().expect("begin")
    };
    assert!(coord.finish_step(g1, Some(h1)).is_none());
    assert!(!coord.should_write(&h1), "hash recorded after save");
    assert_eq!(
        sync_cache_payload(&cache_dir, &key, initial, policy, &coord),
        SyncOutcome::Persisted { hash: h1, wrote_disk: false }
    );

    // Once serialized cache exceeds MAX_CACHE_BYTES, stale file is deleted and last_hash cleared.
    let oversized = vec![0xabu8; MAX_CACHE_BYTES + 1];
    assert_eq!(
        sync_cache_payload(&cache_dir, &key, &oversized, policy, &coord),
        SyncOutcome::Cleared
    );
    assert!(!path.exists(), "stale cache file must be removed when payload exceeds MAX_CACHE_BYTES");
    assert!(coord.should_write(&h1), "cleared last_hash allows fresh write after oversize reset");

    // Failed write (directory path occupied by a regular file) returns SyncOutcome::Failed.
    let blocked_dir = tmp.path().join("blocked-dir");
    fs::write(&blocked_dir, b"not-a-dir").expect("write blocking file");
    assert_eq!(
        sync_cache_payload(&blocked_dir, &key, initial, policy, &coord),
        SyncOutcome::Failed
    );
}

#[test]
fn save_coordinator_shutdown_joins_worker_and_blocks_followup_flushes() {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    };

    struct ExitMark(Arc<AtomicBool>);
    impl Drop for ExitMark {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Release);
        }
    }

    let coord = Arc::new(SaveCoordinator::new(None));
    coord.mark_dirty();
    let first_gen = coord.try_begin_spawn().expect("starts save spawn");
    let (started_tx, started_rx) = mpsc::channel();
    let exited = Arc::new(AtomicBool::new(false));
    let exited_w = Arc::clone(&exited);
    let coord_w = Arc::clone(&coord);

    let handle = std::thread::spawn(move || {
        let _mark = ExitMark(exited_w);
        started_tx.send(()).ok();
        while !coord_w.is_shutdown() {
            std::thread::yield_now();
        }
        // Even if another dirty mark arrived before shutdown, finish_step must stop immediately.
        assert!(coord_w.finish_step(first_gen, None).is_none());
    });
    coord.finish_spawn(Some(handle));
    started_rx.recv().expect("save worker running");

    // Mark dirty again while worker is in flight, latch non-blocking shutdown (as device-lost
    // eviction does), then join on guard teardown.
    coord.mark_dirty();
    coord.mark_shutdown();
    assert!(coord.is_shutdown());
    coord.shutdown_and_join();

    assert!(exited.load(Ordering::Acquire), "shutdown_and_join must join save worker before returning");
    assert!(coord.is_shutdown());
    assert!(!coord.has_pending(), "shutdown coordinator must not report pending flushes");
    assert!(coord.try_begin_spawn().is_none(), "shutdown coordinator must reject new flushes");
}

#[test]
fn parse_env_override_classifies_force_on_force_off_and_default() {
    use super::{EnvOverride, parse_env_override};

    for raw in [None, Some(""), Some("   "), Some("auto"), Some("maybe")] {
        assert_eq!(parse_env_override(raw), EnvOverride::Default, "input={raw:?}");
    }
    for raw in ["1", " 1 ", "true", "TRUE", "on", "On", "yes", "YES"] {
        assert_eq!(parse_env_override(Some(raw)), EnvOverride::ForceOn, "input={raw:?}");
    }
    for raw in ["0", " 0 ", "false", "FALSE", "off", "Off", "no", "NO"] {
        assert_eq!(parse_env_override(Some(raw)), EnvOverride::ForceOff, "input={raw:?}");
    }
}

#[test]
fn proprietary_nvidia_detection_distinguishes_nvidia_from_nvk_mesa_and_other_vendors() {
    use super::{NVIDIA_VENDOR_ID, is_proprietary_nvidia, nvidia_disk_cache_disabled};

    assert!(is_proprietary_nvidia(NVIDIA_VENDOR_ID, "NVIDIA", "570.124.04"));
    assert!(is_proprietary_nvidia(NVIDIA_VENDOR_ID, "", "555.58.02"));
    assert!(!is_proprietary_nvidia(NVIDIA_VENDOR_ID, "NVK", "Mesa 25.0.1"));
    assert!(!is_proprietary_nvidia(NVIDIA_VENDOR_ID, "nvk", "25.0.1"));
    assert!(!is_proprietary_nvidia(NVIDIA_VENDOR_ID, "zink", "Mesa 24.3.0"));
    assert!(!is_proprietary_nvidia(0x1002, "radv", "Mesa 25.0.1"));
    assert!(!is_proprietary_nvidia(0x8086, "Intel open-source Mesa driver", "Mesa 25.0.1"));
    assert!(!is_proprietary_nvidia(0x10005, "llvmpipe", "Mesa 25.0.1 (LLVM 19.1.0)"));

    assert!(nvidia_disk_cache_disabled(Some("0")));
    assert!(nvidia_disk_cache_disabled(Some(" 0 ")));
    assert!(nvidia_disk_cache_disabled(Some("false")));
    assert!(nvidia_disk_cache_disabled(Some("FALSE")));
    assert!(!nvidia_disk_cache_disabled(None));
    assert!(!nvidia_disk_cache_disabled(Some("")));
    assert!(!nvidia_disk_cache_disabled(Some("1")));
    assert!(!nvidia_disk_cache_disabled(Some("true")));
}

#[test]
fn should_open_disk_cache_skips_linux_proprietary_nvidia_and_honors_overrides_and_api_opt_out() {
    use super::{EnvOverride, NVIDIA_VENDOR_ID, should_open_disk_cache};

    // Linux desktop proprietary NVIDIA skips by default unless __GL_SHADER_DISK_CACHE=0 or ForceOn.
    assert!(!should_open_disk_cache(
        EnvOverride::Default, true, true, NVIDIA_VENDOR_ID, "NVIDIA", "570.124.04", None
    ));
    assert!(!should_open_disk_cache(
        EnvOverride::Default, true, true, NVIDIA_VENDOR_ID, "NVIDIA", "570.124.04", Some("1")
    ));
    assert!(should_open_disk_cache(
        EnvOverride::Default, true, true, NVIDIA_VENDOR_ID, "NVIDIA", "570.124.04", Some("0")
    ));
    assert!(should_open_disk_cache(
        EnvOverride::ForceOn, true, true, NVIDIA_VENDOR_ID, "NVIDIA", "570.124.04", None
    ));

    // Linux NVK/Mesa, AMD, Intel, llvmpipe, and Android (even Tegra 0x10DE) stay enabled by default.
    assert!(should_open_disk_cache(
        EnvOverride::Default, true, true, NVIDIA_VENDOR_ID, "NVK", "Mesa 25.0.1", None
    ));
    assert!(should_open_disk_cache(
        EnvOverride::Default, true, true, 0x1002, "radv", "Mesa 25.0.1", None
    ));
    assert!(should_open_disk_cache(
        EnvOverride::Default, true, true, 0x8086, "Intel open-source Mesa driver", "Mesa 25.0.1", None
    ));
    assert!(should_open_disk_cache(
        EnvOverride::Default, true, true, 0x10005, "llvmpipe", "Mesa 25.0.1", None
    ));
    assert!(should_open_disk_cache(
        EnvOverride::Default, true, false, NVIDIA_VENDOR_ID, "NVIDIA", "570.124.04", None
    ));

    // API opt-out (`pipeline_cache(false)`) skips everywhere unless ForceOn overrides it.
    assert!(!should_open_disk_cache(
        EnvOverride::Default, false, true, 0x1002, "radv", "Mesa 25.0.1", None
    ));
    assert!(!should_open_disk_cache(
        EnvOverride::Default, false, false, 0x5143, "Qualcomm", "Adreno", None
    ));
    assert!(should_open_disk_cache(
        EnvOverride::ForceOn, false, true, 0x1002, "radv", "Mesa 25.0.1", None
    ));
    assert!(should_open_disk_cache(
        EnvOverride::ForceOn, false, true, NVIDIA_VENDOR_ID, "NVIDIA", "570.124.04", None
    ));

    // ForceOff disables everywhere regardless of API setting or adapter.
    assert!(!should_open_disk_cache(
        EnvOverride::ForceOff, true, true, 0x1002, "radv", "Mesa 25.0.1", None
    ));
    assert!(!should_open_disk_cache(
        EnvOverride::ForceOff, true, false, 0x5143, "Qualcomm", "Adreno", None
    ));
}

#[test]
fn cache_handle_state_transitions_cover_acquire_release_reopen_race_and_save_drained() {
    use super::{CacheHandleEffect, CacheHandleEvent, CacheHandleState, step_cache_handle};

    let mut state = CacheHandleState::Open(1u32);
    assert_eq!(
        step_cache_handle(&mut state, CacheHandleEvent::Acquire),
        CacheHandleEffect::Use { handle: 1, discard: None }
    );
    assert_eq!(state, CacheHandleState::Open(1));

    // Cannot release while dirty/saving -> stays Open and requests deferred release.
    assert_eq!(
        step_cache_handle(&mut state, CacheHandleEvent::Release { can_release_now: false }),
        CacheHandleEffect::DeferReleaseUntilSaved
    );
    assert_eq!(state, CacheHandleState::Open(1));

    // Clean release transitions Open -> Released and returns handle to drop outside mutex.
    assert_eq!(
        step_cache_handle(&mut state, CacheHandleEvent::Release { can_release_now: true }),
        CacheHandleEffect::DropOutsideLock(1)
    );
    assert_eq!(state, CacheHandleState::Released);

    // Repeated Release / SaveDrained on Released are no-ops.
    assert_eq!(
        step_cache_handle(&mut state, CacheHandleEvent::Release { can_release_now: true }),
        CacheHandleEffect::Noop
    );
    assert_eq!(step_cache_handle(&mut state, CacheHandleEvent::SaveDrained), CacheHandleEffect::Noop);

    // Acquire while Released instructs caller to reopen outside locks.
    assert_eq!(step_cache_handle(&mut state, CacheHandleEvent::Acquire), CacheHandleEffect::Reopen);
    assert_eq!(state, CacheHandleState::Released);

    // Stale InstallReopened (a newer save completed while reopening) stays Released and retries.
    assert_eq!(
        step_cache_handle(&mut state, CacheHandleEvent::InstallReopened { handle: 99, stale: true }),
        CacheHandleEffect::RetryReopen { discard: 99 }
    );
    assert_eq!(state, CacheHandleState::Released);

    // Fresh InstallReopened wins and transitions Released -> Open.
    assert_eq!(
        step_cache_handle(&mut state, CacheHandleEvent::InstallReopened { handle: 2, stale: false }),
        CacheHandleEffect::Use { handle: 2, discard: None }
    );
    assert_eq!(state, CacheHandleState::Open(2));

    // Concurrent InstallReopened keeps existing handle and returns redundant one to drop outside lock.
    assert_eq!(
        step_cache_handle(&mut state, CacheHandleEvent::InstallReopened { handle: 3, stale: false }),
        CacheHandleEffect::Use { handle: 2, discard: Some(3) }
    );
    assert_eq!(state, CacheHandleState::Open(2));

    // SaveDrained transitions Open -> Released.
    assert_eq!(
        step_cache_handle(&mut state, CacheHandleEvent::SaveDrained),
        CacheHandleEffect::DropOutsideLock(2)
    );
    assert_eq!(state, CacheHandleState::Released);
}

#[test]
fn save_coordinator_deferred_release_borrows_pins_reopen_gen_and_fast_worker() {
    use super::{BeginSpawn, FinishSpawnAction, FinishStep, ReleaseDecision, SyncOutcome};

    let coord = SaveCoordinator::new(None);
    assert_eq!(coord.request_release(), ReleaseDecision::ReleaseNow);
    assert!(matches!(coord.try_begin_spawn_for(Some(0)), BeginSpawn::AlreadyCleanRelease(0)));

    // Dirty idle -> FlushThenRelease captures ticket atomically -> Spawn -> Persisted bumps reopen_gen.
    let h1 = *rune_core::blake3::hash(b"saved-1").as_bytes();
    coord.mark_dirty();
    let ReleaseDecision::FlushThenRelease { ticket: t1 } = coord.request_release() else {
        panic!("expected FlushThenRelease for dirty coordinator");
    };
    let BeginSpawn::Spawn { gen_id: g1, prev_worker } = coord.try_begin_spawn_for(Some(t1)) else {
        panic!("expected Spawn for dirty coordinator");
    };
    assert!(prev_worker.is_none());
    let h_noop = std::thread::spawn(|| {});
    assert_eq!(coord.finish_spawn(Some(h_noop)), FinishSpawnAction::Done);
    let FinishStep::Done { release_ticket: Some(emitted) } =
        coord.finish_step_with_release(g1, SyncOutcome::Persisted { hash: h1, wrote_disk: true })
    else {
        panic!("expected Done with release ticket");
    };
    assert_eq!(emitted, t1);
    assert_eq!(coord.reopen_gen(), 1);
    assert!(coord.can_release_for_ticket(t1));

    // Active internal borrow pins release and invalidates prior ticket; end_borrow unpins.
    coord.begin_borrow();
    assert!(!coord.can_release_for_ticket(t1));
    assert_eq!(coord.request_release(), ReleaseDecision::Pinned);
    coord.end_borrow();
    assert_eq!(coord.request_release(), ReleaseDecision::ReleaseNow);

    // SyncOutcome::Failed must NOT advance flushed_gen or emit a release ticket.
    coord.mark_dirty();
    let ReleaseDecision::FlushThenRelease { ticket: t_fail } = coord.request_release() else {
        panic!("expected FlushThenRelease");
    };
    let BeginSpawn::Spawn { gen_id: g_fail, prev_worker } = coord.try_begin_spawn_for(Some(t_fail))
    else {
        panic!("expected Spawn");
    };
    if let Some(prev) = prev_worker {
        prev.join().ok();
    }
    assert_eq!(coord.finish_spawn(Some(std::thread::spawn(|| {}))), FinishSpawnAction::Done);
    assert_eq!(
        coord.finish_step_with_release(g_fail, SyncOutcome::Failed),
        FinishStep::Done { release_ticket: None }
    );
    assert!(coord.has_pending(), "failed sync must leave dirty generation retryable");

    // Stale ticket rejected if activity happened before try_begin_spawn_for runs.
    let ReleaseDecision::FlushThenRelease { ticket: stale_t } = coord.request_release() else {
        panic!("expected FlushThenRelease");
    };
    coord.begin_borrow();
    coord.end_borrow();
    let BeginSpawn::Spawn { gen_id: g_retry, prev_worker } =
        coord.try_begin_spawn_for(Some(stale_t))
    else {
        panic!("expected Spawn");
    };
    if let Some(prev) = prev_worker {
        prev.join().ok();
    }
    assert_eq!(coord.finish_spawn(Some(std::thread::spawn(|| {}))), FinishSpawnAction::Done);
    assert_eq!(
        coord.finish_step_with_release(g_retry, SyncOutcome::Cleared),
        FinishStep::Done { release_ticket: None },
        "stale ticket must not release after intervening borrow"
    );

    // Fast worker finishing BEFORE finish_spawn with a follow-up mark_dirty triggers Respawn.
    coord.mark_dirty();
    let BeginSpawn::Spawn { gen_id: g_fast, prev_worker } = coord.try_begin_spawn_for(None) else {
        panic!("expected Spawn");
    };
    if let Some(prev) = prev_worker {
        prev.join().ok();
    }
    assert_eq!(
        coord.finish_step_with_release(g_fast, SyncOutcome::Cleared),
        FinishStep::Done { release_ticket: None }
    );
    coord.mark_dirty();
    assert_eq!(coord.request_release(), ReleaseDecision::DeferredToInFlightSave);
    assert!(matches!(
        coord.finish_spawn(Some(std::thread::spawn(|| {}))),
        FinishSpawnAction::Respawn { release_ticket: Some(_) }
    ));

    // Unpersistable dirty (e.g. platform_cache_dir() == None) clears cleanly for matching ticket.
    let ReleaseDecision::FlushThenRelease { ticket: t_unp } = coord.request_release() else {
        panic!("expected FlushThenRelease");
    };
    assert!(coord.clear_unpersistable_dirty(t_unp));
    assert!(coord.can_release_for_ticket(t_unp));

    // Reopening after file removal clears last_hash only when reopen_gen still matches.
    let coord_reopen = SaveCoordinator::new(Some(h1));
    assert!(!coord_reopen.should_write(&h1));
    coord_reopen.note_reopened(None, 999, false);
    coord_reopen.end_borrow();
    assert!(!coord_reopen.should_write(&h1), "mismatched reopen_gen must not clear last_hash");
    coord_reopen.note_reopened(None, 0, false);
    coord_reopen.end_borrow();
    assert!(coord_reopen.should_write(&h1), "matching reopen_gen clears last_hash");

    // External clone pin permanently blocks release until shutdown.
    coord.pin_external();
    assert_eq!(coord.request_release(), ReleaseDecision::Pinned);
    coord.shutdown_and_join();
    assert_eq!(coord.request_release(), ReleaseDecision::ShuttingDown);
}

#[test]
fn pipeline_cache_policy_chooses_before_invalidating_and_skips_when_unchanged() {
    assert!(rune_render_core::pipelines::vulkan_cache::pipeline_cache_enabled());
    let log = std::cell::RefCell::new(Vec::new());
    crate::render::device::apply_pipeline_cache(
        false,
        |enabled| {
            log.borrow_mut().push(format!("choose {enabled}"));
            true
        },
        || log.borrow_mut().push("invalidate".into()),
    );
    assert_eq!(*log.borrow(), ["choose false", "invalidate"]);

    log.borrow_mut().clear();
    crate::render::device::apply_pipeline_cache(
        false,
        |enabled| {
            log.borrow_mut().push(format!("choose {enabled}"));
            false
        },
        || log.borrow_mut().push("invalidate".into()),
    );
    assert_eq!(*log.borrow(), ["choose false"]);
}

#[cfg(not(any(target_os = "macos", target_arch = "wasm32")))]
#[test]
#[ignore]
fn set_pipeline_cache_parked_child() {
    let mode = crate::env::var("RUNE_TEST_PIPELINE_CACHE_MODE").expect("test mode");
    let _prewarm = crate::render::lock_prewarm_for_test();
    let Some(gpu) = crate::render::Gpu::test_headless_or_noop() else { return };
    let renderer = crate::render::Renderer::new(&gpu.device, rune_gpu::TextureFormat::Bgra8Unorm);
    crate::render::prewarm::park(gpu, renderer, crate::render::prewarm::PARKED);

    // Repeating default `true` keeps parked GPU everywhere.
    crate::set_pipeline_cache(true);
    let (gpu, renderer) =
        crate::render::prewarm::take().expect("unchanged pipeline_cache keeps parked GPU");
    crate::render::prewarm::park(gpu, renderer, crate::render::prewarm::PARKED);

    crate::set_pipeline_cache(false);
    assert!(!rune_render_core::pipelines::vulkan_cache::pipeline_cache_enabled());
    match mode.as_str() {
        "default-env" => {
            #[cfg(any(target_os = "android", target_os = "linux", target_os = "windows"))]
            assert!(
                crate::render::prewarm::take().is_none(),
                "Linux/Android/Windows must discard parked GPU when pipeline_cache changes under default env",
            );
            #[cfg(not(any(target_os = "android", target_os = "linux", target_os = "windows")))]
            assert!(
                crate::render::prewarm::take().is_some(),
                "unsupported targets must keep parked GPU when pipeline_cache changes under default env",
            );
        }
        "forced-env" => {
            assert!(
                crate::render::prewarm::take().is_some(),
                "RUNE_PIPELINE_CACHE=on override must keep parked GPU when API flag toggles",
            );
        }
        other => panic!("unexpected RUNE_TEST_PIPELINE_CACHE_MODE: {other}"),
    }
    crate::set_pipeline_cache(true);
}

#[cfg(not(any(target_os = "macos", target_arch = "wasm32")))]
#[test]
fn set_pipeline_cache_parked_gpu_invalidation_respects_platform_and_env_override() {
    let exe = std::env::current_exe().expect("test binary path");
    for (mode, env_val) in [("default-env", None), ("forced-env", Some("on"))] {
        let mut cmd = std::process::Command::new(&exe);
        cmd.args([
            "--exact",
            "render::test_suites::pipelines_suite::vulkan_cache_mod::tests::set_pipeline_cache_parked_child",
            "--ignored",
            "--nocapture",
        ])
        .env("RUNE_TEST_PIPELINE_CACHE_MODE", mode);
        match env_val {
            Some(v) => {
                cmd.env("RUNE_PIPELINE_CACHE", v);
            }
            None => {
                cmd.env_remove("RUNE_PIPELINE_CACHE");
            }
        }
        let output = cmd.output().expect("spawn pipeline cache child test");
        assert!(
            output.status.success(),
            "child test ({mode}) failed:\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
    }
}

#[test]
fn windows_dx12_cache_dir_and_disjoint_prefixes() {
    use super::{
        DX12_FILE_PREFIX, DX12_UBER_FILE_PREFIX, WINDOWS_CACHE_APP_DIR, WINDOWS_CACHE_SUBDIR,
        resolve_windows_cache_dir,
    };

    let base = std::env::temp_dir().join("sample-local-app-data");
    let base_str = base.to_str().expect("utf8 path");
    let expected = base.join(WINDOWS_CACHE_APP_DIR).join(WINDOWS_CACHE_SUBDIR);
    assert_eq!(resolve_windows_cache_dir(Some(base_str)), Some(expected));
    assert_eq!(resolve_windows_cache_dir(None), None);
    assert_eq!(resolve_windows_cache_dir(Some("")), None);
    assert_eq!(resolve_windows_cache_dir(Some("relative/local")), None);
    let bad = format!("{base_str}\0tail");
    assert_eq!(resolve_windows_cache_dir(Some(&bad)), None);

    assert_eq!(DX12_UBER_FILE_PREFIX, "dxu-");
    assert_eq!(DX12_FILE_PREFIX, "dx-");
    assert!(!DX12_UBER_FILE_PREFIX.starts_with(DX12_FILE_PREFIX));
    assert!(!DX12_FILE_PREFIX.starts_with(DX12_UBER_FILE_PREFIX));
}

#[test]
fn macos_metal_cache_dir_filename_and_mtl_prefix_storage_round_trip() {
    use super::{
        MACOS_CACHE_APP_DIR, MACOS_CACHE_SUBDIR, METAL_FILE_PREFIX, metal_cache_file_path_in_dir,
        metal_cache_filename, resolve_macos_cache_dir, sync_cache_payload_with_prefix,
        write_cache_file_atomic_in_dir_with_prefix,
    };

    let base = std::env::temp_dir();
    let home = base.join("sample-macos-home");
    let home_str = home.to_str().expect("utf8 home path");
    let expected = home
        .join("Library")
        .join("Caches")
        .join(MACOS_CACHE_APP_DIR)
        .join(MACOS_CACHE_SUBDIR);
    assert_eq!(resolve_macos_cache_dir(Some(home_str)), Some(expected.clone()));
    assert_eq!(resolve_macos_cache_dir(None), None);
    assert_eq!(resolve_macos_cache_dir(Some("")), None);
    assert_eq!(resolve_macos_cache_dir(Some("relative/home")), None);
    let bad = format!("{home_str}\0tail");
    assert_eq!(resolve_macos_cache_dir(Some(&bad)), None);

    let key = compute_cache_key(&sample_key_input());
    let name = metal_cache_filename(&key);
    assert!(name.starts_with(METAL_FILE_PREFIX), "expected mtl- prefix, got {name}");
    assert!(name.ends_with(".bin"), "expected .bin suffix, got {name}");
    assert_eq!(name.len(), METAL_FILE_PREFIX.len() + 16 + 4);
    assert_eq!(metal_cache_file_path_in_dir(&expected, &key), expected.join(&name));

    let dir = TempDir::new("mtl-prefix");
    let payload = b"RUNEMPC1sample-metal-binary-archive-bytes";
    let written = write_cache_file_atomic_in_dir_with_prefix(
        dir.path(),
        METAL_FILE_PREFIX,
        &key,
        payload,
        PrunePolicy::Shared { max_bins: 2 },
    )
    .expect("atomic mtl cache write");
    assert_eq!(written, metal_cache_file_path_in_dir(dir.path(), &key));
    let (loaded, hash) = read_cache_file(&written, &key).expect("read back mtl cache");
    assert_eq!(loaded, payload);
    let coord = SaveCoordinator::new(Some(hash));
    assert_eq!(
        sync_cache_payload_with_prefix(
            dir.path(),
            METAL_FILE_PREFIX,
            &key,
            payload,
            PrunePolicy::Shared { max_bins: 2 },
            &coord,
        ),
        super::SyncOutcome::Persisted { hash, wrote_disk: false },
    );
}
