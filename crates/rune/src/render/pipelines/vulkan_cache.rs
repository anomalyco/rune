//! Persistent wgpu Vulkan [`wgpu::PipelineCache`] storage for Android and Linux desktop.
//!
//! Vulkan drivers on Android (Mali, Adreno, llvmpipe/SwiftShader) and on Linux desktop
//! (NVIDIA, llvmpipe, sandboxed environments without a shared driver cache, plus `wgpu`'s own
//! front-end setup) benefit from persisting `wgpu::PipelineCache::get_data()` across launches and
//! replaying it into `Device::create_pipeline_cache` with `fallback: true`.
//!
//! - **Android:** `<Context.getCacheDir()>/rune-pipeline-cache/vk-<16 hex>.bin` (private per-app
//!   directory; stale `vk-*.bin` files and foreign-PID `.tmp` files are pruned immediately).
//! - **Linux desktop:** `$XDG_CACHE_HOME/rune/pipeline-cache/vk-<16 hex>.bin`, falling back to
//!   `$HOME/.cache/rune/pipeline-cache/vk-<16 hex>.bin` when `XDG_CACHE_HOME` is unset, empty,
//!   relative, or invalid (shared across Rune apps and hybrid GPUs; keeps up to
//!   [`LINUX_MAX_CACHE_FILES`] most-recently-modified `vk-*.bin` files and only removes
//!   foreign-PID `.tmp` files older than [`TMP_ORPHAN_AGE`]).
//!
//! # On-disk envelope (`RUNEVPC1`)
//!
//! Every cache file starts with an 80-byte little-endian header:
//! - `[0..8]`   ASCII magic `b"RUNEVPC1"`
//! - `[8..40]`  32-byte BLAKE3 cache key (vendor, device, adapter name, driver, driver info,
//!   Vulkan `api_version`, `driver_version`, `pipeline_cache_uuid`, pointer width, and build-time
//!   shader fingerprint)
//! - `[40..48]` `u64` little-endian payload byte length (`1..=MAX_CACHE_BYTES`)
//! - `[48..80]` 32-byte BLAKE3 checksum of the opaque `wgpu::PipelineCache` payload
//! - `[80..]`   exact opaque bytes returned by `wgpu::PipelineCache::get_data()`
//!
//! Reads reject symlinks (`symlink_metadata` + `O_NOFOLLOW` on Unix) and non-regular files,
//! enforce a strict read bound (`HEADER_LEN + MAX_CACHE_BYTES`), validate magic, key, exact
//! length, and payload checksum, and fall back cleanly to an empty cache on any mismatch or I/O
//! error. Writes use a unique temp file in the same directory with `create_new(true)` (mode
//! `0o600` on Unix) followed by atomic `rename`, then prune stale cache files.
//!
//! The pure format, key, XDG path resolution, file I/O, and single-flight [`SaveCoordinator`]
//! compile on every non-`wasm32` test target so corruption, truncation, bounds, atomic
//! replacement, pruning, and save coalescing are verified cross-platform.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Subdirectory created under the Android app's `cacheDir`.
#[cfg(any(target_os = "android", test))]
pub(crate) const ANDROID_CACHE_SUBDIR: &str = "rune-pipeline-cache";

/// App directory segment under `$XDG_CACHE_HOME` (or `$HOME/.cache`) on Linux desktop.
#[cfg(any(target_os = "linux", test))]
pub(crate) const LINUX_CACHE_APP_DIR: &str = "rune";

/// Subdirectory under `$XDG_CACHE_HOME/rune` on Linux desktop.
#[cfg(any(target_os = "linux", test))]
pub(crate) const LINUX_CACHE_SUBDIR: &str = "pipeline-cache";

/// Maximum `vk-*.bin` cache files retained in Linux's shared cache directory so multiple Rune
/// apps or hybrid iGPU/dGPU adapters coexist without evicting each other.
#[cfg(any(target_os = "linux", test))]
pub(crate) const LINUX_MAX_CACHE_FILES: usize = 8;

/// Minimum age before a foreign-PID `vk-*.tmp` file in a shared cache directory is considered
/// orphaned and pruned (avoids racing a concurrent Rune process mid-write).
pub(crate) const TMP_ORPHAN_AGE: Duration = Duration::from_secs(300);

/// Versioned envelope magic (`Rune Vulkan Pipeline Cache v1`).
pub(crate) const MAGIC: [u8; 8] = *b"RUNEVPC1";

/// Fixed envelope header size in bytes: magic (8) + key (32) + len (8) + payload BLAKE3 (32).
pub(crate) const HEADER_LEN: usize = 8 + 32 + 8 + 32;

/// Hard upper bound on a single serialized pipeline cache payload (16 MiB).
///
/// Rune's built-in uber, fill, and pass pipelines typically serialize to a few hundred KiB;
/// capping reads and writes at 16 MiB prevents a corrupt or runaway cache file from causing
/// unbounded startup memory allocation.
pub(crate) const MAX_CACHE_BYTES: usize = 16 * 1024 * 1024;

static NEXT_TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Stale-file pruning policy applied after an atomic cache write.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PrunePolicy {
    /// Private per-app cache directory (Android `Context.getCacheDir()`): remove every other
    /// `vk-*.bin` file and any `vk-*.tmp` left by another PID.
    #[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
    Private,
    /// Shared cache directory (Linux `$XDG_CACHE_HOME/rune/pipeline-cache`): keep the just-
    /// written file plus up to `max_bins - 1` most-recently-modified sibling `vk-*.bin` files,
    /// and prune foreign-PID `vk-*.tmp` files only once older than [`TMP_ORPHAN_AGE`].
    #[cfg_attr(not(any(target_os = "linux", test)), allow(dead_code))]
    Shared { max_bins: usize },
}

/// Adapter, driver, ABI, and shader identity fields hashed into a 32-byte cache key.
#[derive(Clone, Copy, Debug)]
pub(crate) struct CacheKeyInput<'a> {
    pub vendor: u32,
    pub device: u32,
    pub name: &'a str,
    pub driver: &'a str,
    pub driver_info: &'a str,
    pub api_version: u32,
    pub driver_version: u32,
    pub pipeline_cache_uuid: [u8; 16],
    pub ptr_width: u8,
    pub shader_fingerprint: &'a str,
    /// Optional per-executable identity (Linux shared cache dir); `None` on Android's private dir.
    pub app_id: Option<&'a str>,
}

fn hash_str_field(hasher: &mut blake3::Hasher, value: &str) {
    hasher.update(&(value.len() as u64).to_le_bytes());
    hasher.update(value.as_bytes());
}

/// Computes the deterministic 32-byte BLAKE3 identity key for a Vulkan adapter and shader build.
///
/// Variable-length string fields are length-prefixed so adjacent fields cannot collide across
/// boundaries.
pub(crate) fn compute_cache_key(input: &CacheKeyInput<'_>) -> [u8; 32] {
    let mut hasher = blake3::Hasher::new();
    hasher.update(&MAGIC);
    hasher.update(&input.vendor.to_le_bytes());
    hasher.update(&input.device.to_le_bytes());
    hash_str_field(&mut hasher, input.name);
    hash_str_field(&mut hasher, input.driver);
    hash_str_field(&mut hasher, input.driver_info);
    hasher.update(&input.api_version.to_le_bytes());
    hasher.update(&input.driver_version.to_le_bytes());
    hasher.update(&input.pipeline_cache_uuid);
    hasher.update(&[input.ptr_width]);
    hash_str_field(&mut hasher, input.shader_fingerprint);
    if let Some(app_id) = input.app_id {
        hash_str_field(&mut hasher, app_id);
    }
    *hasher.finalize().as_bytes()
}

fn key_hex_prefix(key: &[u8; 32]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(16);
    for &byte in &key[..8] {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0x0f) as usize] as char);
    }
    out
}

/// Deterministic ASCII filename for `key` (`vk-<16 hex chars>.bin`).
pub(crate) fn cache_filename(key: &[u8; 32]) -> String {
    format!("vk-{}.bin", key_hex_prefix(key))
}

/// Full cache file path directly inside `cache_dir`.
pub(crate) fn cache_file_path_in_dir(cache_dir: &Path, key: &[u8; 32]) -> PathBuf {
    cache_dir.join(cache_filename(key))
}

/// Validates an environment- or JNI-supplied directory path string before using it.
///
/// Rejects empty strings, embedded NUL bytes, and relative paths (matching the XDG Base
/// Directory Specification requirement that directory env vars be absolute).
pub(crate) fn validate_cache_dir(raw: &str) -> Option<PathBuf> {
    if raw.is_empty() || raw.contains('\0') {
        return None;
    }
    let path = PathBuf::from(raw);
    path.is_absolute().then_some(path)
}

/// Resolves the Linux desktop Vulkan pipeline cache directory per the XDG Base Directory
/// Specification:
/// - `$XDG_CACHE_HOME/rune/pipeline-cache` when `XDG_CACHE_HOME` is non-empty, absolute, and
///   free of embedded NUL bytes;
/// - otherwise `$HOME/.cache/rune/pipeline-cache` when `HOME` is valid and absolute;
/// - otherwise `None` (pipeline cache runs in-memory without disk I/O).
#[cfg(any(target_os = "linux", test))]
pub(crate) fn resolve_linux_cache_dir(
    xdg_cache_home: Option<&str>,
    home: Option<&str>,
) -> Option<PathBuf> {
    if let Some(xdg) = xdg_cache_home.and_then(validate_cache_dir) {
        return Some(xdg.join(LINUX_CACHE_APP_DIR).join(LINUX_CACHE_SUBDIR));
    }
    home.and_then(validate_cache_dir)
        .map(|h| h.join(".cache").join(LINUX_CACHE_APP_DIR).join(LINUX_CACHE_SUBDIR))
}

/// Parses `RUNE_PIPELINE_CACHE`: `"0"`, `"false"`, `"off"`, or `"no"` (case-insensitive)
/// disables disk pipeline caching; unset, empty, or other values leave it enabled.
pub(crate) fn env_allows_cache(value: Option<&str>) -> bool {
    let Some(raw) = value else { return true };
    let trimmed = raw.trim();
    trimmed.is_empty()
        || !matches!(trimmed.to_ascii_lowercase().as_str(), "0" | "false" | "off" | "no")
}

/// Hashes an executable path's raw OS bytes into a fixed-length hex app identity for Linux's
/// shared cache directory so distinct Rune apps do not overwrite each other's cache files.
#[cfg(any(target_os = "linux", test))]
pub(crate) fn app_identity_from_exe_path(path: &Path) -> Option<String> {
    let bytes = path.as_os_str().as_encoded_bytes();
    (!bytes.is_empty()).then(|| blake3::hash(bytes).to_hex().to_string())
}

/// Reason a persisted cache blob was rejected before reaching `create_pipeline_cache`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CacheRejectReason {
    TooSmall,
    BadMagic,
    KeyMismatch,
    EmptyPayload,
    TooLarge,
    LengthMismatch,
    ChecksumMismatch,
}

/// Wraps `payload` in the validated `RUNEVPC1` envelope, returning `None` if `payload` is empty
/// or exceeds [`MAX_CACHE_BYTES`].
pub(crate) fn encode_cache(key: &[u8; 32], payload: &[u8]) -> Option<Vec<u8>> {
    if payload.is_empty() || payload.len() > MAX_CACHE_BYTES {
        return None;
    }
    let payload_hash = blake3::hash(payload);
    let mut out = Vec::with_capacity(HEADER_LEN + payload.len());
    out.extend_from_slice(&MAGIC);
    out.extend_from_slice(key);
    out.extend_from_slice(&(payload.len() as u64).to_le_bytes());
    out.extend_from_slice(payload_hash.as_bytes());
    out.extend_from_slice(payload);
    Some(out)
}

/// Validates a `RUNEVPC1` envelope and returns `(payload, payload_hash)`.
pub(crate) fn decode_cache<'a>(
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
    let actual_hash = *blake3::hash(payload).as_bytes();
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
pub(crate) fn read_cache_file(path: &Path, expected_key: &[u8; 32]) -> Option<(Vec<u8>, [u8; 32])> {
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
    let (payload, hash) = decode_cache(&buf, expected_key).ok()?;
    Some((payload.to_vec(), hash))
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

fn is_vk_bin(name: &str) -> bool {
    name.starts_with("vk-") && name.ends_with(".bin")
}

fn is_other_pid_tmp(name: &str, current_pid: u32) -> bool {
    let Some(stem) = name.strip_prefix("vk-").and_then(|s| s.strip_suffix(".tmp")) else {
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
pub(crate) fn is_expired_orphan_tmp(
    modified: SystemTime,
    now: SystemTime,
    max_age: Duration,
) -> bool {
    now.duration_since(modified).is_ok_and(|age| age >= max_age)
}

fn prune_stale_files(dir: &Path, keep_name: &str, policy: PrunePolicy) {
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
                if is_vk_bin(name_str) || is_other_pid_tmp(name_str, current_pid) {
                    remove_file_quiet(&entry.path());
                }
            }
        }
        PrunePolicy::Shared { max_bins } => {
            let now = rune_core::time::system_now();
            let mut siblings: Vec<(SystemTime, String, PathBuf)> = Vec::new();
            for entry in entries.flatten() {
                let name = entry.file_name();
                let Some(name_str) = name.to_str() else {
                    continue;
                };
                if name_str == keep_name {
                    continue;
                }
                if is_vk_bin(name_str) {
                    let modified = entry
                        .metadata()
                        .and_then(|m| m.modified())
                        .unwrap_or(UNIX_EPOCH);
                    siblings.push((modified, name_str.to_owned(), entry.path()));
                } else if is_other_pid_tmp(name_str, current_pid)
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
                siblings.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
                for (_, _, path) in siblings.into_iter().skip(keep_siblings) {
                    remove_file_quiet(&path);
                }
            }
        }
    }
}

/// Persists `payload` atomically into `cache_dir` via a unique same-directory temporary file and
/// `rename`, then applies `policy` to prune stale cache files.
pub(crate) fn write_cache_file_atomic_in_dir(
    cache_dir: &Path,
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

    let final_name = cache_filename(key);
    let final_path = cache_dir.join(&final_name);
    let seq = NEXT_TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_name = format!("vk-{}-{}-{seq}.tmp", key_hex_prefix(key), std::process::id());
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
    prune_stale_files(cache_dir, &final_name, policy);
    Ok(final_path)
}

struct SaveState {
    dirty_gen: u64,
    flushed_gen: u64,
    in_flight: bool,
    last_hash: Option<[u8; 32]>,
}

/// Single-flight dirty-generation coordinator for asynchronous pipeline cache saves.
///
/// Guarantees at most one background write thread runs per device at a time, coalesces rapid
/// consecutive pipeline compiles, skips disk writes when `get_data()` returns the exact same
/// BLAKE3 hash that was loaded or last persisted, and recovers cleanly if a save thread panics
/// or fails to spawn.
pub(crate) struct SaveCoordinator {
    state: Mutex<SaveState>,
}

impl SaveCoordinator {
    pub(crate) fn new(initial_hash: Option<[u8; 32]>) -> Self {
        Self {
            state: Mutex::new(SaveState {
                dirty_gen: 0,
                flushed_gen: 0,
                in_flight: false,
                last_hash: initial_hash,
            }),
        }
    }

    /// Marks that a new render pipeline was created against the device's `PipelineCache`.
    pub(crate) fn mark_dirty(&self) {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        s.dirty_gen = s.dirty_gen.wrapping_add(1);
    }

    /// Returns `true` when unsaved pipeline compilations are waiting and no save is in flight.
    pub(crate) fn has_pending(&self) -> bool {
        let s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        !s.in_flight && s.dirty_gen != s.flushed_gen
    }

    /// Claims the single in-flight save slot if dirty work is pending.
    pub(crate) fn try_begin_flush(&self) -> Option<u64> {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if s.in_flight || s.dirty_gen == s.flushed_gen {
            return None;
        }
        s.in_flight = true;
        Some(s.dirty_gen)
    }

    /// Returns `true` when `payload_hash` differs from the last loaded or saved payload hash.
    pub(crate) fn should_write(&self, payload_hash: &[u8; 32]) -> bool {
        let s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        s.last_hash != Some(*payload_hash)
    }

    /// Clears the recorded on-disk hash (e.g. after deleting an oversized cache file).
    pub(crate) fn clear_last_hash(&self) {
        self.set_last_hash(None);
    }

    /// Replaces the recorded on-disk payload hash (e.g. after lazily reloading `vk-*.bin`).
    pub(crate) fn set_last_hash(&self, hash: Option<[u8; 32]>) {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).last_hash = hash;
    }

    /// Records completion of `attempted_gen` and returns a newer generation if another compile
    /// arrived while saving, keeping `in_flight` held; otherwise releases `in_flight`.
    pub(crate) fn finish_step(
        &self,
        attempted_gen: u64,
        persisted_hash: Option<[u8; 32]>,
    ) -> Option<u64> {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        s.flushed_gen = attempted_gen;
        if let Some(hash) = persisted_hash {
            s.last_hash = Some(hash);
        }
        if s.dirty_gen != s.flushed_gen {
            Some(s.dirty_gen)
        } else {
            s.in_flight = false;
            None
        }
    }

    /// Releases `in_flight` without advancing `flushed_gen` (thread spawn failure or panic).
    pub(crate) fn abort_flush(&self) {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        s.in_flight = false;
    }
}

/// Persists `bytes` into `dir` when within [`MAX_CACHE_BYTES`] and changed; deletes any stale
/// on-disk cache file when `bytes.len() > MAX_CACHE_BYTES` so the next launch starts fresh.
pub(crate) fn sync_cache_payload(
    dir: &Path,
    key: &[u8; 32],
    bytes: &[u8],
    policy: PrunePolicy,
    coordinator: &SaveCoordinator,
) -> Option<[u8; 32]> {
    if bytes.is_empty() {
        return None;
    }
    if bytes.len() > MAX_CACHE_BYTES {
        remove_file_quiet(&cache_file_path_in_dir(dir, key));
        coordinator.clear_last_hash();
        return None;
    }
    let hash = *blake3::hash(bytes).as_bytes();
    (!coordinator.should_write(&hash)
        || write_cache_file_atomic_in_dir(dir, key, bytes, policy).is_ok())
    .then_some(hash)
}

/// Caller activity observed while a single-flight background flush step is running.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FlushActivity {
    /// Neither `Acquire` nor `MarkDirty` arrived during this flush step.
    Quiet,
    /// A caller borrowed the handle mid-flush without marking dirty yet; keep it loaded.
    Reacquired,
    /// A pipeline compiled mid-flush; another flush step will run immediately.
    Dirty,
    /// A pipeline compiled mid-flush and another caller later acquired the handle.
    DirtyAndReacquired,
}

/// Explicit residency state machine for a device's live Vulkan `wgpu::PipelineCache` handle.
///
/// Dropping the live handle after a quiet flush lets Vulkan drivers release duplicate
/// uncompressed ISA/IR tables from host anonymous RSS while `vk-*.bin` remains on disk.
/// A later `Acquire` lazily reloads `vk-*.bin` outside any mutex.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum DiskCacheState<C> {
    Unloaded,
    LoadedClean { cache: C },
    LoadedDirty { cache: C },
    Flushing { cache: C, activity: FlushActivity },
}

impl<C> Default for DiskCacheState<C> {
    fn default() -> Self {
        Self::Unloaded
    }
}

impl<C> DiskCacheState<C> {
    pub(crate) fn cache(&self) -> Option<&C> {
        match self {
            Self::Unloaded => None,
            Self::LoadedClean { cache }
            | Self::LoadedDirty { cache }
            | Self::Flushing { cache, .. } => Some(cache),
        }
    }
}

pub(crate) enum DiskCacheEvent<C> {
    Acquire,
    Install(C),
    MarkDirty,
    BeginFlush,
    ContinueFlush,
    FinishFlush,
    AbortFlush,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct DiskCacheEffect<C> {
    /// Cloned active handle returned to `Acquire` or `Install`.
    pub(crate) handle: Option<C>,
    /// Handle evicted from `DiskCacheState`; caller must drop outside any mutex.
    pub(crate) drop_handle: Option<C>,
    /// Whether the event advanced state (or installed `fresh` into `Unloaded`).
    pub(crate) changed: bool,
}

/// Pure transition function for [`DiskCacheState`]. Never performs I/O or drops `C` inline.
pub(crate) fn step_disk_cache<C: Clone>(
    state: &mut DiskCacheState<C>,
    event: DiskCacheEvent<C>,
) -> DiskCacheEffect<C> {
    use {DiskCacheEvent as E, DiskCacheState as S, FlushActivity as A};
    let noop = |handle| DiskCacheEffect { handle, drop_handle: None, changed: false };
    match event {
        E::Acquire => match state {
            S::Unloaded => noop(None),
            S::LoadedClean { cache } | S::LoadedDirty { cache } => noop(Some(cache.clone())),
            S::Flushing { cache, activity } => {
                *activity = match *activity {
                    A::Quiet | A::Reacquired => A::Reacquired,
                    A::Dirty | A::DirtyAndReacquired => A::DirtyAndReacquired,
                };
                noop(Some(cache.clone()))
            }
        },
        E::Install(fresh) => match state {
            S::Unloaded => {
                let active = fresh.clone();
                *state = S::LoadedClean { cache: fresh };
                DiskCacheEffect { handle: Some(active), drop_handle: None, changed: true }
            }
            S::LoadedClean { cache } | S::LoadedDirty { cache } => {
                DiskCacheEffect { handle: Some(cache.clone()), drop_handle: Some(fresh), changed: false }
            }
            S::Flushing { cache, activity } => {
                *activity = match *activity {
                    A::Quiet | A::Reacquired => A::Reacquired,
                    A::Dirty | A::DirtyAndReacquired => A::DirtyAndReacquired,
                };
                DiskCacheEffect { handle: Some(cache.clone()), drop_handle: Some(fresh), changed: false }
            }
        },
        E::MarkDirty => match std::mem::take(state) {
            S::Unloaded => noop(None),
            S::LoadedClean { cache } | S::LoadedDirty { cache } => {
                *state = S::LoadedDirty { cache };
                DiskCacheEffect { handle: None, drop_handle: None, changed: true }
            }
            S::Flushing { cache, .. } => {
                *state = S::Flushing { cache, activity: A::Dirty };
                DiskCacheEffect { handle: None, drop_handle: None, changed: true }
            }
        },
        E::BeginFlush => match std::mem::take(state) {
            S::LoadedDirty { cache } => {
                *state = S::Flushing { cache, activity: A::Quiet };
                DiskCacheEffect { handle: None, drop_handle: None, changed: true }
            }
            other => { *state = other; noop(None) }
        },
        E::ContinueFlush => match std::mem::take(state) {
            S::Flushing { cache, activity } => {
                let next = match activity {
                    A::Quiet | A::Dirty => A::Quiet,
                    A::Reacquired | A::DirtyAndReacquired => A::Reacquired,
                };
                *state = S::Flushing { cache, activity: next };
                DiskCacheEffect { handle: None, drop_handle: None, changed: true }
            }
            other => { *state = other; noop(None) }
        },
        E::FinishFlush => match std::mem::take(state) {
            S::Flushing { cache, activity: A::Quiet } => {
                DiskCacheEffect { handle: None, drop_handle: Some(cache), changed: true }
            }
            S::Flushing { cache, activity: A::Reacquired } => {
                *state = S::LoadedClean { cache };
                noop(None)
            }
            S::Flushing { cache, activity: A::Dirty | A::DirtyAndReacquired } => {
                *state = S::LoadedDirty { cache };
                noop(None)
            }
            other => { *state = other; noop(None) }
        },
        E::AbortFlush => match std::mem::take(state) {
            S::Flushing { cache, .. } => {
                *state = S::LoadedDirty { cache };
                DiskCacheEffect { handle: None, drop_handle: None, changed: true }
            }
            other => { *state = other; noop(None) }
        },
    }
}

#[cfg(any(target_os = "android", target_os = "linux"))]
mod runtime {
    use std::path::PathBuf;
    use std::sync::{Arc, OnceLock};

    use super::{
        CacheKeyInput, DiskCacheEvent, DiskCacheState, PrunePolicy, SaveCoordinator,
        cache_file_path_in_dir, compute_cache_key, env_allows_cache, read_cache_file,
        step_disk_cache, sync_cache_payload,
    };

    fn disk_cache_enabled() -> bool {
        env_allows_cache(rune_core::env::var("RUNE_PIPELINE_CACHE").as_deref())
    }

    #[cfg(target_os = "android")]
    fn current_app_identity() -> Option<&'static str> { None }

    #[cfg(target_os = "linux")]
    fn current_app_identity() -> Option<&'static str> {
        static APP_ID: OnceLock<Option<String>> = OnceLock::new();
        APP_ID
            .get_or_init(|| {
                let exe = std::env::current_exe().ok()?;
                let resolved = std::fs::canonicalize(&exe).unwrap_or(exe);
                super::app_identity_from_exe_path(&resolved)
            })
            .as_deref()
    }

    #[cfg(target_os = "android")]
    fn platform_cache_dir() -> Option<PathBuf> {
        crate::platform::android::pipeline_cache::cache_dir()
            .map(|dir| dir.join(super::ANDROID_CACHE_SUBDIR))
    }

    #[cfg(target_os = "linux")]
    fn platform_cache_dir() -> Option<PathBuf> {
        let xdg = rune_core::env::var("XDG_CACHE_HOME");
        let home = rune_core::env::var("HOME");
        super::resolve_linux_cache_dir(xdg.as_deref(), home.as_deref())
    }

    #[cfg(target_os = "android")]
    const fn platform_prune_policy() -> PrunePolicy {
        PrunePolicy::Private
    }

    #[cfg(target_os = "linux")]
    const fn platform_prune_policy() -> PrunePolicy {
        PrunePolicy::Shared { max_bins: super::LINUX_MAX_CACHE_FILES }
    }

    fn current_shader_fingerprint() -> &'static str {
        static FINGERPRINT: OnceLock<String> = OnceLock::new();
        FINGERPRINT
            .get_or_init(|| {
                let mut h = blake3::Hasher::new();
                h.update(env!("CARGO_PKG_VERSION").as_bytes());
                h.update(&[0]);
                h.update(crate::render::vulkan_shader_fingerprint().as_bytes());
                h.finalize().to_hex().to_string()
            })
            .as_str()
    }

    #[allow(unsafe_code)]
    fn vulkan_device_props(adapter: &wgpu::Adapter) -> (u32, u32, [u8; 16]) {
        // SAFETY: borrows the Vulkan HAL adapter only to copy its immutable
        // `VkPhysicalDeviceProperties` value (API version, driver version, pipeline cache UUID).
        if let Some(hal) = unsafe { adapter.as_hal::<wgpu::hal::api::Vulkan>() } {
            let props = hal.physical_device_capabilities().properties();
            return (props.api_version, props.driver_version, props.pipeline_cache_uuid);
        }
        (0, 0, [0u8; 16])
    }

    /// Per-device Vulkan `wgpu::PipelineCache` paired with its persistence key and async save
    /// coordinator. Held inside `DevicePipelineCache`'s store so device drop or loss releases any
    /// live `wgpu::PipelineCache` handle before `wgpu::Device` drops, and unloaded after each
    /// quiet flush so Vulkan drivers do not retain duplicate uncompressed ISA/IR tables in RSS.
    pub(crate) struct DeviceDiskCache {
        state: DiskCacheState<wgpu::PipelineCache>,
        key: [u8; 32],
        coordinator: Arc<SaveCoordinator>,
    }

    struct FlushGuard<F: FnOnce()> {
        on_abort: Option<F>,
    }

    impl<F: FnOnce()> Drop for FlushGuard<F> {
        fn drop(&mut self) {
            if let Some(f) = self.on_abort.take() {
                f();
            }
        }
    }

    impl DeviceDiskCache {
        /// Initializes lazy Vulkan pipeline-cache metadata for `(adapter, device)` without keeping
        /// a live `wgpu::PipelineCache` handle until the first pipeline compiles.
        ///
        /// Returns `None` on non-Vulkan backends (e.g. GLES, noop) or when
        /// `Features::PIPELINE_CACHE` is not enabled on `device`.
        pub(crate) fn open(adapter: &wgpu::Adapter, device: &wgpu::Device) -> Option<Self> {
            if !disk_cache_enabled() {
                return None;
            }
            let info = adapter.get_info();
            if info.backend != wgpu::Backend::Vulkan
                || !device.features().contains(wgpu::Features::PIPELINE_CACHE)
            {
                return None;
            }
            let (api_version, driver_version, pipeline_cache_uuid) = vulkan_device_props(adapter);
            let key = compute_cache_key(&CacheKeyInput {
                vendor: info.vendor,
                device: info.device,
                name: &info.name,
                driver: &info.driver,
                driver_info: &info.driver_info,
                api_version,
                driver_version,
                pipeline_cache_uuid,
                ptr_width: std::mem::size_of::<usize>() as u8,
                shader_fingerprint: current_shader_fingerprint(),
                app_id: current_app_identity(),
            });
            Some(Self {
                state: DiskCacheState::Unloaded,
                key,
                coordinator: Arc::new(SaveCoordinator::new(None)),
            })
        }

        /// Reads `vk-<key>.bin` (if valid) and constructs a live `wgpu::PipelineCache` outside
        /// any device-cache mutex.
        pub(crate) fn load_handle(
            device: &wgpu::Device,
            key: &[u8; 32],
        ) -> (wgpu::PipelineCache, Option<[u8; 32]>) {
            let loaded = Self::flush_dir_if_enabled()
                .and_then(|dir| read_cache_file(&cache_file_path_in_dir(&dir, key), key));
            let (initial_data, initial_hash) = match loaded {
                Some((bytes, hash)) => (Some(bytes), Some(hash)),
                None => (None, None),
            };
            #[allow(unsafe_code)]
            // SAFETY: `DeviceDiskCache::open` verified `Features::PIPELINE_CACHE` on `device`.
            // When `initial_data` is `Some`, the bytes were loaded from the user's/app's cache
            // directory without following symlinks, passed bounded regular-file size checks,
            // matched `MAGIC`, matched the BLAKE3 adapter/driver/UUID/shader key, and matched
            // their BLAKE3 payload checksum. `fallback: true` instructs wgpu to initialize an
            // empty cache cleanly if the driver or wgpu header rejects it.
            let cache = unsafe {
                device.create_pipeline_cache(&wgpu::PipelineCacheDescriptor {
                    label: Some("rune-vk-pipeline-cache"),
                    data: initial_data.as_deref(),
                    fallback: true,
                })
            };
            (cache, initial_hash)
        }

        pub(crate) fn key(&self) -> [u8; 32] {
            self.key
        }

        pub(crate) fn try_acquire(&mut self) -> Option<wgpu::PipelineCache> {
            step_disk_cache(&mut self.state, DiskCacheEvent::Acquire).handle
        }

        /// Installs a lazily loaded cache handle, returning `(active, redundant_to_drop)`.
        /// Callers must drop any redundant handle outside the device-cache mutex.
        pub(crate) fn install_loaded(
            &mut self,
            fresh: wgpu::PipelineCache,
            loaded_hash: Option<[u8; 32]>,
        ) -> (wgpu::PipelineCache, Option<wgpu::PipelineCache>) {
            let eff = step_disk_cache(&mut self.state, DiskCacheEvent::Install(fresh));
            if eff.changed {
                self.coordinator.set_last_hash(loaded_hash);
            }
            let Some(active) = eff.handle else {
                unreachable!("DiskCacheEvent::Install always yields an active handle");
            };
            (active, eff.drop_handle)
        }

        pub(crate) fn mark_dirty(&mut self) {
            if step_disk_cache(&mut self.state, DiskCacheEvent::MarkDirty).changed {
                self.coordinator.mark_dirty();
            }
        }

        pub(crate) fn snapshot_handle(&self) -> Option<wgpu::PipelineCache> {
            self.state.cache().cloned()
        }

        pub(crate) fn has_pending(&self) -> bool {
            matches!(self.state, DiskCacheState::LoadedDirty { .. })
                && self.coordinator.has_pending()
        }

        pub(crate) fn flush_dir_if_enabled() -> Option<PathBuf> {
            disk_cache_enabled().then(platform_cache_dir).flatten()
        }

        pub(crate) fn begin_flush(&mut self) -> Option<([u8; 32], Arc<SaveCoordinator>, u64)> {
            if !matches!(self.state, DiskCacheState::LoadedDirty { .. }) {
                return None;
            }
            let gen_id = self.coordinator.try_begin_flush()?;
            let eff = step_disk_cache(&mut self.state, DiskCacheEvent::BeginFlush);
            debug_assert!(eff.changed);
            Some((self.key, Arc::clone(&self.coordinator), gen_id))
        }

        /// Records completion of `attempted_gen`, returning `(next_gen, handle_to_drop)`.
        /// Callers must drop any returned handle outside the device-cache mutex.
        pub(crate) fn finish_flush_step(
            &mut self,
            attempted_gen: u64,
            persisted_hash: Option<[u8; 32]>,
        ) -> (Option<u64>, Option<wgpu::PipelineCache>) {
            let next = self.coordinator.finish_step(attempted_gen, persisted_hash);
            let event = if next.is_some() {
                DiskCacheEvent::ContinueFlush
            } else {
                DiskCacheEvent::FinishFlush
            };
            let eff = step_disk_cache(&mut self.state, event);
            (next, eff.drop_handle)
        }

        pub(crate) fn abort_flush(&mut self) {
            let _eff = step_disk_cache(&mut self.state, DiskCacheEvent::AbortFlush);
            self.coordinator.abort_flush();
        }

        /// Spawns the single-flight background save worker. `snapshot` retrieves a fresh
        /// `wgpu::PipelineCache::get_data()` blob via a weak reference so no strong GPU handles
        /// are held across file I/O; `finish` commits each step and drops the live handle outside
        /// the mutex once no further compiles or concurrent acquires remain.
        pub(crate) fn spawn_flush(
            dir: PathBuf,
            key: [u8; 32],
            coordinator: Arc<SaveCoordinator>,
            first_gen: u64,
            snapshot: impl Fn() -> Option<Vec<u8>> + Send + 'static,
            finish: impl Fn(u64, Option<[u8; 32]>) -> Option<u64> + Send + 'static,
            abort: impl Fn() + Send + 'static,
        ) -> bool {
            let policy = platform_prune_policy();
            std::thread::Builder::new()
                .name("rune-vk-cache-save".into())
                .spawn(move || {
                    let mut guard = FlushGuard { on_abort: Some(abort) };
                    let mut current = Some(first_gen);
                    while let Some(gen_id) = current {
                        let Some(bytes) = snapshot() else {
                            // Advance flushed_gen so a driver returning `None` from `get_data()`
                            // does not respawn a save thread on every present.
                            current = finish(gen_id, None);
                            continue;
                        };
                        let persisted = sync_cache_payload(&dir, &key, &bytes, policy, &coordinator);
                        current = finish(gen_id, persisted);
                    }
                    guard.on_abort = None;
                })
                .is_ok()
        }
    }
}

#[cfg(any(target_os = "android", target_os = "linux"))]
pub(crate) use runtime::DeviceDiskCache;

#[cfg(test)]
#[path = "vulkan_cache_tests.rs"]
mod tests;
