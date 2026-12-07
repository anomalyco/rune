use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use super::pipeline_cache::{
    CACHE_SUBDIR, CacheKeyInput, CacheRejectReason, HEADER_LEN, MAGIC, MAX_CACHE_BYTES,
    SaveCoordinator, cache_file_path, cache_filename, compute_cache_key, decode_cache,
    encode_cache, read_cache_file, validate_cache_dir, write_cache_file_atomic,
};

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "rune-android-pc-test-{tag}-{}-{id}",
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
        vendor: 0x13b5,
        device: 0x92020010,
        name: "Mali-G710",
        driver: "Mali",
        driver_info: "44.0.0",
        api_version: (1 << 22) | (3 << 12),
        driver_version: 0x002c_0000,
        pipeline_cache_uuid: [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16],
        ptr_width: 8,
        shader_fingerprint: "deadbeef01234567",
    }
}

#[test]
fn cache_key_changes_for_every_identity_field_and_resists_boundary_collisions() {
    let base = sample_key_input();
    let base_key = compute_cache_key(&base);
    assert_eq!(base_key, compute_cache_key(&base), "key must be deterministic");

    assert_ne!(base_key, compute_cache_key(&CacheKeyInput { vendor: 0x5143, ..base }));
    assert_ne!(base_key, compute_cache_key(&CacheKeyInput { device: 0x0703_0001, ..base }));
    assert_ne!(base_key, compute_cache_key(&CacheKeyInput { name: "Mali-G715", ..base }));
    assert_ne!(base_key, compute_cache_key(&CacheKeyInput { driver: "Adreno", ..base }));
    assert_ne!(base_key, compute_cache_key(&CacheKeyInput { driver_info: "44.0.1", ..base }));
    assert_ne!(base_key, compute_cache_key(&CacheKeyInput { api_version: 1 << 22, ..base }));
    assert_ne!(base_key, compute_cache_key(&CacheKeyInput { driver_version: 0x002c_0001, ..base }));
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
fn decode_rejects_corrupt_truncated_trailing_and_mismatched_headers() {
    let key = compute_cache_key(&sample_key_input());
    let other_key = compute_cache_key(&CacheKeyInput { driver_version: 99, ..sample_key_input() });
    let payload = b"vulkan-driver-cache-blob-1234";
    let valid = encode_cache(&key, payload).expect("encode");

    assert_eq!(decode_cache(&valid[..HEADER_LEN - 1], &key), Err(CacheRejectReason::TooSmall));

    let mut bad_magic = valid.clone();
    bad_magic[7] = b'2';
    assert_eq!(decode_cache(&bad_magic, &key), Err(CacheRejectReason::BadMagic));

    assert_eq!(decode_cache(&valid, &other_key), Err(CacheRejectReason::KeyMismatch));

    let mut zero_len = valid.clone();
    zero_len[40..48].copy_from_slice(&0u64.to_le_bytes());
    assert_eq!(decode_cache(&zero_len, &key), Err(CacheRejectReason::EmptyPayload));

    let mut huge_len = valid.clone();
    huge_len[40..48].copy_from_slice(&((MAX_CACHE_BYTES as u64) + 1).to_le_bytes());
    assert_eq!(decode_cache(&huge_len, &key), Err(CacheRejectReason::TooLarge));

    let truncated = &valid[..valid.len() - 1];
    assert_eq!(decode_cache(truncated, &key), Err(CacheRejectReason::LengthMismatch));

    let mut trailing = valid.clone();
    trailing.push(0x00);
    assert_eq!(decode_cache(&trailing, &key), Err(CacheRejectReason::LengthMismatch));

    let mut bitflip = valid.clone();
    let last = bitflip.len() - 1;
    bitflip[last] ^= 0x80;
    assert_eq!(decode_cache(&bitflip, &key), Err(CacheRejectReason::ChecksumMismatch));
}

#[test]
fn atomic_write_and_read_round_trip_replaces_existing_and_leaves_no_temp_files() {
    let tmp = TempDir::new("roundtrip");
    let key = compute_cache_key(&sample_key_input());

    let first = b"initial-uber-pipeline-cache";
    let path1 = write_cache_file_atomic(tmp.path(), &key, first).expect("first write");
    assert_eq!(path1, cache_file_path(tmp.path(), &key));
    let (read1, hash1) = read_cache_file(&path1, &key).expect("first read");
    assert_eq!(read1, first);
    assert_eq!(hash1, *blake3::hash(first).as_bytes());

    let second = b"updated-uber-plus-blur-pipeline-cache-longer";
    let path2 = write_cache_file_atomic(tmp.path(), &key, second).expect("second atomic write");
    assert_eq!(path2, path1);
    let (read2, hash2) = read_cache_file(&path2, &key).expect("second read");
    assert_eq!(read2, second);
    assert_eq!(hash2, *blake3::hash(second).as_bytes());

    let entries: Vec<String> = fs::read_dir(tmp.path().join(CACHE_SUBDIR))
        .expect("read cache dir")
        .map(|e| e.expect("entry").file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(entries, vec![cache_filename(&key)], "no leftover .tmp files allowed");
}

#[test]
fn read_cache_file_gracefully_returns_none_for_invalid_files() {
    let tmp = TempDir::new("invalid");
    let key = compute_cache_key(&sample_key_input());
    let path = cache_file_path(tmp.path(), &key);
    assert!(read_cache_file(&path, &key).is_none(), "missing file");

    let dir = tmp.path().join(CACHE_SUBDIR);
    fs::create_dir_all(&dir).expect("mkdir");

    // Corrupt bytes.
    fs::write(&path, b"not-a-valid-cache").expect("write corrupt");
    assert!(read_cache_file(&path, &key).is_none(), "corrupt file");

    // Truncated valid envelope.
    let valid = encode_cache(&key, b"abcdef").expect("encode");
    fs::write(&path, &valid[..HEADER_LEN + 2]).expect("write truncated");
    assert!(read_cache_file(&path, &key).is_none(), "truncated file");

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

#[test]
fn write_cache_file_prunes_stale_vk_bins_and_preserves_unrelated_files() {
    let tmp = TempDir::new("prune");
    let old_key = compute_cache_key(&CacheKeyInput { shader_fingerprint: "old", ..sample_key_input() });
    let new_key = compute_cache_key(&CacheKeyInput { shader_fingerprint: "new", ..sample_key_input() });
    assert_ne!(cache_filename(&old_key), cache_filename(&new_key));

    let old_path = write_cache_file_atomic(tmp.path(), &old_key, b"old-cache").expect("old write");
    let cache_dir = tmp.path().join(CACHE_SUBDIR);
    let other_pid = std::process::id().wrapping_add(1).max(1);
    let orphan_tmp = cache_dir.join(format!("vk-0123456789abcdef-{other_pid}-0.tmp"));
    let live_tmp = cache_dir.join(format!("vk-0123456789abcdef-{}-999.tmp", std::process::id()));
    let unrelated = cache_dir.join("keep.txt");
    fs::write(&orphan_tmp, b"partial").expect("write orphan tmp");
    fs::write(&live_tmp, b"inflight").expect("write live tmp");
    fs::write(&unrelated, b"keep").expect("write unrelated");

    let new_path = write_cache_file_atomic(tmp.path(), &new_key, b"new-cache").expect("new write");
    assert!(!old_path.exists(), "stale vk-*.bin must be pruned");
    assert!(!orphan_tmp.exists(), "orphaned vk-*.tmp from another PID must be pruned");
    assert!(live_tmp.exists(), "in-flight vk-*.tmp from current PID must be preserved");
    assert!(new_path.exists(), "new cache file must remain");
    assert!(unrelated.exists(), "unrelated files must not be deleted");
}

#[test]
fn save_coordinator_coalesces_skips_unchanged_and_recovers_on_abort() {
    let h1 = *blake3::hash(b"v1").as_bytes();
    let h2 = *blake3::hash(b"v2").as_bytes();
    let coord = SaveCoordinator::new(Some(h1));

    assert!(coord.try_begin_flush().is_none(), "clean coordinator starts idle");
    assert!(!coord.should_write(&h1), "loaded hash skips redundant disk write");
    assert!(coord.should_write(&h2), "new hash triggers write");

    // Multiple rapid dirty marks coalesce into one in-flight flush.
    coord.mark_dirty();
    coord.mark_dirty();
    let g1 = coord.try_begin_flush().expect("starts flush");
    assert!(coord.try_begin_flush().is_none(), "single-flight blocks concurrent flush");

    // Another compile while flushing forces one follow-up iteration.
    coord.mark_dirty();
    let g2 = coord.finish_step(g1, Some(h2)).expect("follow-up gen returned");
    assert_ne!(g1, g2);
    assert!(!coord.should_write(&h2), "persisted hash recorded");

    // No further dirty marks -> flush completes and releases slot.
    assert!(coord.finish_step(g2, Some(h2)).is_none());
    assert!(coord.try_begin_flush().is_none());

    // Abort preserves dirty work so a later flush retries.
    coord.mark_dirty();
    let g3 = coord.try_begin_flush().expect("begins third flush");
    coord.abort_flush();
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
