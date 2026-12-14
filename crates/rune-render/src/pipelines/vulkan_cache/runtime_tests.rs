use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use super::{
    METAL_DIRECT_MAGIC, METAL_SIDECAR_LEN, parse_metal_direct_sidecar, verify_direct_metalar,
};
use crate::pipelines::vulkan_cache::{
    MAX_CACHE_BYTES, METAL_FILE_PREFIX, PrunePolicy, cache_file_path_in_dir_with_prefix,
    read_cache_file, storage::write_cache_file_atomic_in_dir_with_prefix,
};

static TEST_SEQ: AtomicU64 = AtomicU64::new(0);

fn temp_dir(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "rune-metalar-verify-{label}-{}-{}",
        std::process::id(),
        TEST_SEQ.fetch_add(1, Ordering::Relaxed),
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn make_sidecar(metal_key: &[u8; 32], raw_len: u64) -> [u8; METAL_SIDECAR_LEN] {
    let mut sidecar = [0u8; METAL_SIDECAR_LEN];
    sidecar[..8].copy_from_slice(METAL_DIRECT_MAGIC);
    sidecar[8..40].copy_from_slice(metal_key);
    sidecar[40..48].copy_from_slice(&raw_len.to_le_bytes());
    // Trailing 32-byte raw hash slot stays in the 80-byte sidecar format; startup validation does
    // not hash the `.metalar` payload synchronously.
    sidecar[48..80].fill(0xA5);
    sidecar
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
fn verify_direct_metalar_accepts_valid_regular_file_without_content_hashing() {
    let dir = temp_dir("valid");
    let archive = dir.join("mtl-test.metalar");
    // Arbitrary payload bytes whose BLAKE3 does not match sidecar[48..80]: O(1) fstat validation
    // must still accept because MTLBinaryArchive verifies binary integrity itself.
    let payload = vec![0x5Au8; 1024];
    fs::write(&archive, &payload).expect("write archive");

    let key = [0x11; 32];
    let sidecar = make_sidecar(&key, payload.len() as u64);
    let (metal_key, raw_len) = parse_metal_direct_sidecar(&sidecar).expect("valid sidecar");
    assert!(verify_direct_metalar(&archive, metal_key, raw_len));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn verify_direct_metalar_rejects_missing_wrong_len_zero_key_symlink_and_dir() {
    let dir = temp_dir("reject");
    let archive = dir.join("mtl-test.metalar");
    let key = [0x22; 32];

    // Missing file.
    assert!(!verify_direct_metalar(&archive, &key, 128));

    // Wrong length (shorter and longer) and out-of-bounds / zero key.
    fs::write(&archive, vec![0x33u8; 128]).expect("write archive");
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
    let dir_len = fs::metadata(&subdir).expect("stat subdir").len().max(1);
    assert!(!verify_direct_metalar(&subdir, &key, dir_len));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn sidecar_envelope_key_mismatch_and_end_to_end_validation() {
    let dir = temp_dir("envelope");
    let cache_key = [0x77; 32];
    let wrong_cache_key = [0x88; 32];
    let metal_key = [0x99; 32];

    let archive = dir.join("mtl-live.metalar");
    fs::write(&archive, [0xCDu8; 256]).expect("write archive");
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

    let _ = fs::remove_dir_all(&dir);
}
