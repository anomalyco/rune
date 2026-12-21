use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use super::{
    AcquireMode, DeviceDiskCache, DiskReleaseAction, METAL_DIRECT_MAGIC, METAL_SIDECAR_LEN,
    parse_metal_direct_sidecar, verify_direct_metalar,
};
use crate::pipelines::vulkan_cache::{
    HEADER_LEN, MAGIC, MAX_CACHE_BYTES, METAL_FILE_PREFIX, PrunePolicy, VULKAN_FILE_PREFIX,
    VulkanCacheTier, cache_file_path_in_dir_with_prefix, read_cache_file,
    storage::write_cache_file_atomic_in_dir_with_prefix,
};

static TEST_SEQ: AtomicU64 = AtomicU64::new(0);

fn temp_dir(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "rune-metalar-verify-{label}-{}-{}",
        std::process::id(),
        TEST_SEQ.fetch_add(1, Ordering::Relaxed),
    ));
    drop(fs::remove_dir_all(&dir));
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn make_sidecar(metal_key: &[u8; 32], raw_len: u64) -> [u8; METAL_SIDECAR_LEN] {
    let mut sidecar = [0u8; METAL_SIDECAR_LEN];
    sidecar[..8].copy_from_slice(METAL_DIRECT_MAGIC);
    sidecar[8..40].copy_from_slice(metal_key);
    sidecar[40..48].copy_from_slice(&raw_len.to_le_bytes());
    // Trailing 32-byte raw hash slot stays in the 80-byte sidecar format; startup validation
    // verifies O(1) metadata + 4-byte Metal archive header without hashing the full payload.
    sidecar[48..80].fill(0xA5);
    sidecar
}

fn make_metalar(magic: &[u8; 4], total_len: usize) -> Vec<u8> {
    let mut payload = vec![0x5Au8; total_len];
    payload[..4].copy_from_slice(magic);
    payload
}

#[test]
fn parse_sidecar_accepts_valid_header_and_rejects_malformed_fields() {
    let key = [0x42; 32];
    let valid = make_sidecar(&key, 4096);
    assert_eq!(parse_metal_direct_sidecar(&valid), Some((&key, 4096)));

    // Wrong length (truncated or trailing byte).
    assert_eq!(
        parse_metal_direct_sidecar(&valid[..METAL_SIDECAR_LEN - 1]),
        None
    );
    let mut oversized_sidecar = valid.to_vec();
    oversized_sidecar.push(0);
    assert_eq!(parse_metal_direct_sidecar(&oversized_sidecar), None);

    // Wrong magic.
    let mut bad_magic = valid;
    bad_magic[..8].copy_from_slice(b"RUNEMPC1");
    assert_eq!(parse_metal_direct_sidecar(&bad_magic), None);

    // All-zero metal_key rejected.
    let zero_key = make_sidecar(&[0u8; 32], 4096);
    assert_eq!(parse_metal_direct_sidecar(&zero_key), None);

    // Zero or > MAX_CACHE_BYTES raw_len rejected.
    let zero_len = make_sidecar(&key, 0);
    assert_eq!(parse_metal_direct_sidecar(&zero_len), None);
    let too_big = make_sidecar(&key, MAX_CACHE_BYTES as u64 + 1);
    assert_eq!(parse_metal_direct_sidecar(&too_big), None);
}

#[test]
fn verify_direct_metalar_accepts_mtlb_and_mtla_without_full_content_hashing() {
    let dir = temp_dir("valid");
    let key = [0x11; 32];

    for (name, magic) in [("mtl-b.metalar", b"MTLB"), ("mtl-a.metalar", b"MTLA")] {
        let archive = dir.join(name);
        // Arbitrary trailing payload bytes whose BLAKE3 does not match sidecar[48..80]: O(1)
        // validation checks fstat + 4-byte Metal archive header while MTLBinaryArchive checks full
        // binary integrity on open.
        let payload = make_metalar(magic, 1024);
        fs::write(&archive, &payload).expect("write archive");

        let sidecar = make_sidecar(&key, payload.len() as u64);
        let (metal_key, raw_len) = parse_metal_direct_sidecar(&sidecar).expect("valid sidecar");
        assert!(verify_direct_metalar(&archive, metal_key, raw_len));
    }

    drop(fs::remove_dir_all(&dir));
}

#[test]
fn verify_direct_metalar_rejects_missing_corrupt_header_wrong_len_zero_key_symlink_and_dir() {
    let dir = temp_dir("reject");
    let archive = dir.join("mtl-test.metalar");
    let key = [0x22; 32];

    // Missing file.
    assert!(!verify_direct_metalar(&archive, &key, 128));

    // Valid length but invalid 4-byte archive header magic.
    fs::write(&archive, vec![0x33u8; 128]).expect("write corrupt header archive");
    assert!(!verify_direct_metalar(&archive, &key, 128));

    // Truncated < 4-byte file rejected.
    let tiny = dir.join("mtl-tiny.metalar");
    fs::write(&tiny, b"MTL").expect("write tiny file");
    assert!(!verify_direct_metalar(&tiny, &key, 3));

    // Wrong length (shorter and longer) and out-of-bounds / zero key on a valid MTLB file.
    fs::write(&archive, make_metalar(b"MTLB", 128)).expect("write valid archive");
    assert!(!verify_direct_metalar(&archive, &key, 127));
    assert!(!verify_direct_metalar(&archive, &key, 129));
    assert!(!verify_direct_metalar(&archive, &key, 0));
    assert!(!verify_direct_metalar(
        &archive,
        &key,
        MAX_CACHE_BYTES as u64 + 1
    ));
    assert!(!verify_direct_metalar(&archive, &[0u8; 32], 128));

    // Symlink rejected (symlink_metadata + O_NOFOLLOW).
    let link = dir.join("mtl-link.metalar");
    std::os::unix::fs::symlink(&archive, &link).expect("create symlink");
    assert!(!verify_direct_metalar(&link, &key, 128));

    // Directory (non-regular file) rejected.
    let subdir = dir.join("mtl-dir.metalar");
    fs::create_dir(&subdir).expect("create subdir");
    let dir_len = fs::metadata(&subdir).expect("stat subdir").len().max(4);
    assert!(!verify_direct_metalar(&subdir, &key, dir_len));

    drop(fs::remove_dir_all(&dir));
}

#[test]
fn sidecar_envelope_key_mismatch_and_end_to_end_validation() {
    let dir = temp_dir("envelope");
    let cache_key = [0x77; 32];
    let wrong_cache_key = [0x88; 32];
    let metal_key = [0x99; 32];

    let archive = dir.join("mtl-live.metalar");
    fs::write(&archive, make_metalar(b"MTLB", 256)).expect("write archive");
    let sidecar = make_sidecar(&metal_key, 256);
    write_cache_file_atomic_in_dir_with_prefix(
        &dir,
        METAL_FILE_PREFIX,
        &cache_key,
        &sidecar,
        PrunePolicy::Shared { max_bins: 4 },
    )
    .expect("write sidecar");

    let sidecar_path = cache_file_path_in_dir_with_prefix(&dir, METAL_FILE_PREFIX, &cache_key);
    assert!(read_cache_file(&sidecar_path, &wrong_cache_key).is_none());

    let (payload, _) = read_cache_file(&sidecar_path, &cache_key).expect("read matching sidecar");
    let (parsed_key, parsed_len) = parse_metal_direct_sidecar(&payload).expect("parse sidecar");
    assert_eq!(parsed_key, &metal_key);
    assert_eq!(parsed_len, 256);
    assert!(verify_direct_metalar(&archive, parsed_key, parsed_len));

    drop(fs::remove_dir_all(&dir));
}

#[test]
fn released_disk_cache_starts_closed_and_requests_reopen() {
    let key = [0xAB; 32];
    let mut dc = DeviceDiskCache::new_released(key);
    assert!(!dc.is_handle_open());
    assert!(!dc.has_loaded_blob());
    assert!(!dc.has_pending());
    assert!(dc.snapshot_if_open().is_none());
    assert_eq!(dc.save_handle().0, key);
    assert!(matches!(dc.request_release(), DiskReleaseAction::None));
    assert!(dc.release_for_ticket(0).is_none());
    assert!(!dc.sync_metal_epoch());
    assert_eq!(dc.try_acquire(AcquireMode::InternalBorrow).err(), Some((key, 0)));
    assert_eq!(dc.try_acquire(AcquireMode::ExternalPin).err(), Some((key, 0)));
    assert!(!dc.has_pending());
    assert!(!dc.coordinator().is_shutdown());
}

#[test]
fn note_compiled_on_released_disk_cache_does_not_mark_dirty_or_flush() {
    let key = [0xCD; 32];
    let mut dc = DeviceDiskCache::new_released(key);
    dc.note_compiled();
    assert!(!dc.is_handle_open());
    assert!(!dc.has_pending());
    assert_eq!(dc.coordinator().try_begin_spawn(), None);
    assert!(matches!(dc.request_release(), DiskReleaseAction::None));

    let snapped = Arc::new(AtomicUsize::new(0));
    let snapped_w = Arc::clone(&snapped);
    let released = Arc::new(AtomicUsize::new(0));
    let released_w = Arc::clone(&released);
    DeviceDiskCache::flush_async_with_release(
        VulkanCacheTier::Auxiliary,
        key,
        dc.coordinator(),
        None,
        move || {
            snapped_w.fetch_add(1, Ordering::Relaxed);
            None
        },
        move |_| {
            released_w.fetch_add(1, Ordering::Relaxed);
        },
    );
    dc.coordinator().shutdown_and_join();
    assert_eq!(snapped.load(Ordering::Relaxed), 0);
    assert_eq!(released.load(Ordering::Relaxed), 0);
    assert!(!dc.has_pending());
}

#[test]
fn read_cache_file_strips_header_in_place_and_rejects_empty_or_mismatched_lengths() {
    let dir = temp_dir("inplace");
    let key = [0x55; 32];

    // Empty file and header-only RUNEVPC1 envelope are both rejected by `decode_cache`.
    let empty_file = dir.join("vk-empty-file.bin");
    fs::write(&empty_file, b"").expect("write empty file");
    assert!(read_cache_file(&empty_file, &key).is_none());

    let mut empty_env = [0u8; HEADER_LEN];
    empty_env[..8].copy_from_slice(&MAGIC);
    empty_env[8..40].copy_from_slice(&key);
    empty_env[40..48].copy_from_slice(&0u64.to_le_bytes());
    empty_env[48..80].copy_from_slice(rune_core::blake3::hash(b"").as_bytes());
    let empty_payload_file = dir.join("vk-empty-payload.bin");
    fs::write(&empty_payload_file, empty_env).expect("write header-only envelope");
    assert!(read_cache_file(&empty_payload_file, &key).is_none());

    // Non-empty payloads shorter than, equal to, and larger than `HEADER_LEN` (overlapping shift).
    for (idx, len) in [1usize, 17, HEADER_LEN, 4096 + 13].into_iter().enumerate() {
        let expected: Vec<u8> = (0..len)
            .map(|i| ((i.wrapping_mul(31).wrapping_add(idx * 17)) & 0xff) as u8)
            .collect();
        let path = write_cache_file_atomic_in_dir_with_prefix(
            &dir,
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
        let trailing_path = dir.join(format!("vk-trailing-{len}.bin"));
        fs::write(&trailing_path, &with_trailing).expect("write trailing");
        assert!(read_cache_file(&trailing_path, &key).is_none());

        let trunc_path = dir.join(format!("vk-trunc-{len}.bin"));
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

    drop(fs::remove_dir_all(&dir));
}
