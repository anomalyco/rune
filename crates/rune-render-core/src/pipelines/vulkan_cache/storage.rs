//! On-disk `RUNEVPC1` envelope encoding, bounded validated reads, atomic temp-file writes, and
//! stale-file pruning for Vulkan pipeline caches.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use super::{
    HEADER_LEN, KeyHexPrefix, MAGIC, MAX_CACHE_BYTES, SaveCoordinator, TMP_ORPHAN_AGE,
    VULKAN_FILE_PREFIX, cache_file_path_in_dir_with_prefix, cache_filename_with_prefix,
};

static NEXT_TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Stale-file pruning policy applied after an atomic cache write.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PrunePolicy {
    /// Private per-app cache directory (Android `Context.getCacheDir()`): remove every other
    /// `vk-*.bin` file and any `vk-*.tmp` left by another PID.
    #[cfg_attr(not(any(target_os = "android", any(test, feature = "test-hooks"))), allow(dead_code))]
    Private,
    /// Shared cache directory (Linux `$XDG_CACHE_HOME/rune/pipeline-cache`): keep the just-
    /// written file plus up to `max_bins - 1` most-recently-modified sibling `vk-*.bin` files,
    /// and prune foreign-PID `vk-*.tmp` files only once older than [`TMP_ORPHAN_AGE`].
    #[cfg_attr(not(any(target_os = "linux", target_os = "macos", target_os = "windows", any(test, feature = "test-hooks"))), allow(dead_code))]
    Shared { max_bins: usize },
}

/// Reason a persisted cache blob was rejected before reaching `create_pipeline_cache`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CacheRejectReason {
    TooSmall,
    BadMagic,
    KeyMismatch,
    EmptyPayload,
    TooLarge,
    LengthMismatch,
    ChecksumMismatch,
}

/// Result of attempting to synchronize a serialized `wgpu::PipelineCache` payload to disk.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SyncOutcome {
    /// Payload hash matched the last on-disk blob (`wrote_disk: false`) or was written atomically
    /// (`wrote_disk: true`). Safe to advance `flushed_gen`.
    Persisted { hash: [u8; 32], wrote_disk: bool },
    /// Driver returned an empty blob or an oversized blob whose stale cache file was removed.
    /// Safe to advance `flushed_gen` without recording a persisted hash.
    Cleared,
    /// Snapshot was unavailable (already released or evicted) or the atomic disk write failed.
    /// Must NOT advance `flushed_gen` or release the handle.
    Failed,
}

/// Wraps `payload` in the validated `RUNEVPC1` envelope, returning `None` if `payload` is empty
/// or exceeds [`MAX_CACHE_BYTES`].
pub fn encode_cache(key: &[u8; 32], payload: &[u8]) -> Option<Vec<u8>> {
    if payload.is_empty() || payload.len() > MAX_CACHE_BYTES {
        return None;
    }
    let payload_hash = rune_core::blake3::hash(payload);
    let mut out = Vec::with_capacity(HEADER_LEN + payload.len());
    out.extend_from_slice(&MAGIC);
    out.extend_from_slice(key);
    out.extend_from_slice(&(payload.len() as u64).to_le_bytes());
    out.extend_from_slice(payload_hash.as_bytes());
    out.extend_from_slice(payload);
    Some(out)
}

/// Validates a `RUNEVPC1` envelope and returns `(payload, payload_hash)`.
pub fn decode_cache<'a>(
    bytes: &'a [u8],
    expected_key: &[u8; 32],
) -> Result<(&'a [u8], [u8; 32]), CacheRejectReason> {
    if bytes.len() < HEADER_LEN {
        return Err(CacheRejectReason::TooSmall);
    }
    if bytes[0..8] != MAGIC {
        return Err(CacheRejectReason::BadMagic);
    }
    if bytes[8..40] != expected_key[..] {
        return Err(CacheRejectReason::KeyMismatch);
    }
    let mut len_bytes = [0u8; 8];
    len_bytes.copy_from_slice(&bytes[40..48]);
    let declared_len = u64::from_le_bytes(len_bytes);
    if declared_len == 0 {
        return Err(CacheRejectReason::EmptyPayload);
    }
    if declared_len > MAX_CACHE_BYTES as u64 {
        return Err(CacheRejectReason::TooLarge);
    }
    let payload = &bytes[HEADER_LEN..];
    if payload.len() as u64 != declared_len {
        return Err(CacheRejectReason::LengthMismatch);
    }
    let mut expected_hash = [0u8; 32];
    expected_hash.copy_from_slice(&bytes[48..80]);
    let actual_hash = *rune_core::blake3::hash(payload).as_bytes();
    if actual_hash != expected_hash {
        return Err(CacheRejectReason::ChecksumMismatch);
    }
    Ok((payload, actual_hash))
}

fn open_read_no_follow(path: &Path) -> io::Result<File> {
    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW);
    }
    opts.open(path)
}

/// Reads and validates a persisted cache file with strict regular-file and size bounds.
///
/// Any missing, symlinked, non-regular, oversized, truncated, stale, or corrupted file returns
/// `None` so startup falls back seamlessly to an empty pipeline cache.
pub fn read_cache_file(path: &Path, expected_key: &[u8; 32]) -> Option<(Vec<u8>, [u8; 32])> {
    let link_meta = fs::symlink_metadata(path).ok()?;
    if !link_meta.file_type().is_file() {
        return None;
    }
    let max_total = (HEADER_LEN + MAX_CACHE_BYTES) as u64;
    let file = open_read_no_follow(path).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.file_type().is_file() {
        return None;
    }
    let declared_file_len = meta.len();
    if declared_file_len < HEADER_LEN as u64 || declared_file_len > max_total {
        return None;
    }
    let cap = usize::try_from(declared_file_len).ok()?;
    let mut buf = Vec::with_capacity(cap);
    let mut limited = file.take(max_total + 1);
    limited.read_to_end(&mut buf).ok()?;
    if buf.len() as u64 > max_total {
        return None;
    }
    let hash = decode_cache(&buf, expected_key).ok()?.1;
    // Strip the validated `RUNEVPC1` header in place instead of cloning into a second `Vec<u8>`.
    buf.drain(..HEADER_LEN);
    Some((buf, hash))
}

fn open_temp_file(path: &Path) -> io::Result<File> {
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    opts.open(path)
}

fn remove_file_quiet(path: &Path) {
    drop(fs::remove_file(path));
}

fn is_cache_bin(name: &str, prefix: &str) -> bool {
    name.starts_with(prefix) && name.ends_with(".bin")
}

fn is_other_pid_tmp(name: &str, prefix: &str, current_pid: u32) -> bool {
    let Some(stem) = name.strip_prefix(prefix).and_then(|s| s.strip_suffix(".tmp")) else {
        return false;
    };
    let mut parts = stem.split('-');
    let (Some(_key), Some(pid_str), Some(_seq), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return false;
    };
    pid_str.parse::<u32>().is_ok_and(|pid| pid != current_pid)
}

/// Returns `true` when `modified` is at least `max_age` older than `now` (clock skew into the
/// future returns `false` so live concurrent temp files are never removed prematurely).
pub fn is_expired_orphan_tmp(
    modified: SystemTime,
    now: SystemTime,
    max_age: Duration,
) -> bool {
    now.duration_since(modified).is_ok_and(|age| age >= max_age)
}

fn prune_stale_files(dir: &Path, prefix: &str, keep_name: &str, policy: PrunePolicy) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let current_pid = std::process::id();
    match policy {
        PrunePolicy::Private => {
            for entry in entries.flatten() {
                let name = entry.file_name();
                let Some(name_str) = name.to_str() else {
                    continue;
                };
                if name_str == keep_name {
                    continue;
                }
                if is_cache_bin(name_str, prefix) || is_other_pid_tmp(name_str, prefix, current_pid) {
                    remove_file_quiet(&entry.path());
                }
            }
        }
        PrunePolicy::Shared { max_bins } => {
            let now = rune_core::time::system_now();
            let mut siblings: Vec<(SystemTime, String, PathBuf)> = Vec::with_capacity(max_bins.min(64));
            for entry in entries.flatten() {
                let name = entry.file_name();
                let Some(name_str) = name.to_str() else {
                    continue;
                };
                if name_str == keep_name {
                    continue;
                }
                if is_cache_bin(name_str, prefix) {
                    let modified = entry
                        .metadata()
                        .and_then(|m| m.modified())
                        .unwrap_or(UNIX_EPOCH);
                    siblings.push((modified, name_str.to_owned(), entry.path()));
                } else if is_other_pid_tmp(name_str, prefix, current_pid)
                    && entry
                        .metadata()
                        .and_then(|m| m.modified())
                        .is_ok_and(|m| is_expired_orphan_tmp(m, now, TMP_ORPHAN_AGE))
                {
                    remove_file_quiet(&entry.path());
                }
            }
            let keep_siblings = max_bins.saturating_sub(1);
            if siblings.len() > keep_siblings {
                if keep_siblings > 0 {
                    rune_core::sort::small_sort_unstable_by(&mut siblings, |a, b| {
                        b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)).is_lt()
                    });
                }
                for (_, _, path) in &siblings[keep_siblings..] {
                    remove_file_quiet(path);
                }
            }
        }
    }
}

/// Persists `payload` atomically into `cache_dir` under `<prefix><16 hex>.bin` via a unique
/// same-directory temporary file and `rename`, then applies `policy` to prune stale sibling files.
pub fn write_cache_file_atomic_in_dir_with_prefix(
    cache_dir: &Path,
    prefix: &str,
    key: &[u8; 32],
    payload: &[u8],
    policy: PrunePolicy,
) -> io::Result<PathBuf> {
    let encoded = encode_cache(key, payload).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "pipeline cache payload is empty or exceeds MAX_CACHE_BYTES",
        )
    })?;
    fs::create_dir_all(cache_dir)?;

    let final_name = cache_filename_with_prefix(prefix, key);
    let final_path = cache_dir.join(&final_name);
    let seq = NEXT_TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_name = format!("{prefix}{}-{}-{seq}.tmp", KeyHexPrefix(key), std::process::id());
    let tmp_path = cache_dir.join(tmp_name);

    let write_res = (|| -> io::Result<()> {
        let mut file = open_temp_file(&tmp_path)?;
        file.write_all(&encoded)?;
        file.flush()?;
        Ok(())
    })();
    if let Err(err) = write_res {
        remove_file_quiet(&tmp_path);
        return Err(err);
    }
    if let Err(err) = fs::rename(&tmp_path, &final_path) {
        remove_file_quiet(&tmp_path);
        return Err(err);
    }
    prune_stale_files(cache_dir, prefix, &final_name, policy);
    Ok(final_path)
}

/// Persists `payload` atomically into `cache_dir` (`vk-<16 hex>.bin`) via a unique
/// same-directory temporary file and `rename`, then applies `policy` to prune stale cache files.
pub fn write_cache_file_atomic_in_dir(
    cache_dir: &Path,
    key: &[u8; 32],
    payload: &[u8],
    policy: PrunePolicy,
) -> io::Result<PathBuf> {
    write_cache_file_atomic_in_dir_with_prefix(cache_dir, VULKAN_FILE_PREFIX, key, payload, policy)
}

/// Persists `bytes` into `dir` under `<prefix><16 hex>.bin` when within [`MAX_CACHE_BYTES`] and
/// changed; deletes any stale on-disk cache file when `bytes.len() > MAX_CACHE_BYTES`.
pub fn sync_cache_payload_with_prefix(
    dir: &Path,
    prefix: &str,
    key: &[u8; 32],
    bytes: &[u8],
    policy: PrunePolicy,
    coordinator: &SaveCoordinator,
) -> SyncOutcome {
    if bytes.is_empty() {
        return SyncOutcome::Cleared;
    }
    if bytes.len() > MAX_CACHE_BYTES {
        remove_file_quiet(&cache_file_path_in_dir_with_prefix(dir, prefix, key));
        coordinator.clear_last_hash();
        return SyncOutcome::Cleared;
    }
    let hash = *rune_core::blake3::hash(bytes).as_bytes();
    if !coordinator.should_write(&hash) {
        return SyncOutcome::Persisted { hash, wrote_disk: false };
    }
    match write_cache_file_atomic_in_dir_with_prefix(dir, prefix, key, bytes, policy) {
        Ok(_) => SyncOutcome::Persisted { hash, wrote_disk: true },
        Err(_) => SyncOutcome::Failed,
    }
}

/// Persists `bytes` into `dir` (`vk-<16 hex>.bin`) when within [`MAX_CACHE_BYTES`] and changed;
/// deletes any stale on-disk cache file when `bytes.len() > MAX_CACHE_BYTES` so the next launch
/// starts fresh.
pub fn sync_cache_payload(
    dir: &Path,
    key: &[u8; 32],
    bytes: &[u8],
    policy: PrunePolicy,
    coordinator: &SaveCoordinator,
) -> SyncOutcome {
    sync_cache_payload_with_prefix(dir, VULKAN_FILE_PREFIX, key, bytes, policy, coordinator)
}
