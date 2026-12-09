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
use std::sync::{Condvar, Mutex};
use std::thread::JoinHandle;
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
    spawning: bool,
    shutdown: bool,
    last_hash: Option<[u8; 32]>,
    worker: Option<JoinHandle<()>>,
}

/// Single-flight dirty-generation coordinator for asynchronous pipeline cache saves.
///
/// Guarantees at most one background write thread runs per device at a time, coalesces rapid
/// compiles, skips unchanged writes, recovers on panic/spawn failure, and joins any active
/// worker on [`Self::shutdown_and_join`] so no thread touches Vulkan after `Gpu` drops.
pub(crate) struct SaveCoordinator {
    state: Mutex<SaveState>,
    spawn_done: Condvar,
}

impl SaveCoordinator {
    pub(crate) fn new(initial_hash: Option<[u8; 32]>) -> Self {
        Self {
            state: Mutex::new(SaveState {
                dirty_gen: 0, flushed_gen: 0, in_flight: false, spawning: false,
                shutdown: false, last_hash: initial_hash, worker: None,
            }),
            spawn_done: Condvar::new(),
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
        !s.shutdown && !s.in_flight && s.dirty_gen != s.flushed_gen
    }

    #[cfg(test)]
    pub(crate) fn try_begin_flush(&self) -> Option<u64> { self.begin_inner(false) }

    /// Claims the single in-flight save slot and marks a thread spawn in progress.
    pub(crate) fn try_begin_spawn(&self) -> Option<u64> { self.begin_inner(true) }

    fn begin_inner(&self, spawning: bool) -> Option<u64> {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if s.shutdown || s.in_flight || s.dirty_gen == s.flushed_gen { return None; }
        s.in_flight = true;
        s.spawning = spawning;
        Some(s.dirty_gen)
    }

    /// Publishes the spawned save worker handle (or clears `in_flight` on spawn failure) and
    /// reaps any previously finished handle outside the mutex.
    pub(crate) fn finish_spawn(&self, worker: Option<JoinHandle<()>>) {
        let prev = {
            let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
            s.spawning = false;
            let prev = match worker {
                Some(h) => s.worker.replace(h),
                None => { s.in_flight = false; None }
            };
            self.spawn_done.notify_all();
            prev
        };
        if let Some(h) = prev { h.join().ok(); }
    }

    /// Returns `true` once shutdown has been requested (device evicted or dropping).
    pub(crate) fn is_shutdown(&self) -> bool {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).shutdown
    }

    /// Non-blocking shutdown latch (safe inside `set_device_lost_callback`).
    pub(crate) fn mark_shutdown(&self) {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).shutdown = true;
    }

    /// Latches shutdown, waits for any in-progress spawn to publish its handle, and joins the
    /// active save worker outside the mutex so no thread touches Vulkan past teardown.
    pub(crate) fn shutdown_and_join(&self) {
        let worker = {
            let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
            s.shutdown = true;
            while s.spawning { s = self.spawn_done.wait(s).unwrap_or_else(|e| e.into_inner()); }
            s.worker.take()
        };
        if let Some(h) = worker { h.join().ok(); }
    }

    /// Returns `true` when `payload_hash` differs from the last loaded or saved payload hash.
    pub(crate) fn should_write(&self, payload_hash: &[u8; 32]) -> bool {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).last_hash != Some(*payload_hash)
    }

    /// Clears the recorded on-disk hash (e.g. after deleting an oversized cache file).
    pub(crate) fn clear_last_hash(&self) {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).last_hash = None;
    }

    /// Records completion of `attempted_gen` and returns a newer generation if another compile
    /// arrived while saving (unless shutting down); otherwise releases `in_flight`.
    pub(crate) fn finish_step(&self, attempted_gen: u64, persisted_hash: Option<[u8; 32]>) -> Option<u64> {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        s.flushed_gen = attempted_gen;
        if let Some(hash) = persisted_hash { s.last_hash = Some(hash); }
        if !s.shutdown && s.dirty_gen != s.flushed_gen { Some(s.dirty_gen) } else { s.in_flight = false; None }
    }

    /// Releases `in_flight` without advancing `flushed_gen` (thread spawn failure, panic, or shutdown).
    pub(crate) fn abort_flush(&self) {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).in_flight = false;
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

#[cfg(any(target_os = "android", target_os = "linux"))]
mod runtime {
    use std::path::PathBuf;
    use std::sync::{Arc, OnceLock};

    use super::{
        CacheKeyInput, PrunePolicy, SaveCoordinator, cache_file_path_in_dir, compute_cache_key,
        env_allows_cache, read_cache_file, sync_cache_payload,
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
    /// coordinator. Held inside `DevicePipelineCache`'s store so device drop or loss releases the
    /// `wgpu::PipelineCache` handle before `wgpu::Device` drops.
    pub(crate) struct DeviceDiskCache {
        cache: wgpu::PipelineCache,
        key: [u8; 32],
        coordinator: Arc<SaveCoordinator>,
    }

    struct FlushGuard {
        coordinator: Arc<SaveCoordinator>,
        armed: bool,
    }

    impl Drop for FlushGuard {
        fn drop(&mut self) {
            if self.armed { self.coordinator.abort_flush(); }
        }
    }

    impl DeviceDiskCache {
        /// Opens or initializes the Vulkan `wgpu::PipelineCache` for `(adapter, device)`.
        /// Returns `None` on non-Vulkan backends or when `Features::PIPELINE_CACHE` is absent.
        pub(crate) fn open(adapter: &wgpu::Adapter, device: &wgpu::Device) -> Option<Self> {
            if !disk_cache_enabled() { return None; }
            let info = adapter.get_info();
            if info.backend != wgpu::Backend::Vulkan || !device.features().contains(wgpu::Features::PIPELINE_CACHE) {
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
            let loaded = platform_cache_dir()
                .and_then(|dir| read_cache_file(&cache_file_path_in_dir(&dir, &key), &key));
            let (initial_data, initial_hash) = match loaded {
                Some((bytes, hash)) => (Some(bytes), Some(hash)),
                None => (None, None),
            };
            #[allow(unsafe_code)]
            // SAFETY: `Features::PIPELINE_CACHE` is checked above. When `initial_data` is `Some`,
            // the bytes were loaded from the user's/app's cache directory without following
            // symlinks, passed bounded regular-file size checks, matched `MAGIC`, matched the
            // BLAKE3 adapter/driver/UUID/shader key, and matched their BLAKE3 payload checksum.
            // `fallback: true` instructs wgpu to initialize an empty cache cleanly if the driver
            // or wgpu header rejects it.
            let cache = unsafe {
                device.create_pipeline_cache(&wgpu::PipelineCacheDescriptor {
                    label: Some("rune-vk-pipeline-cache"),
                    data: initial_data.as_deref(),
                    fallback: true,
                })
            };
            Some(Self {
                cache,
                key,
                coordinator: Arc::new(SaveCoordinator::new(initial_hash)),
            })
        }

        pub(crate) fn pipeline_cache(&self) -> wgpu::PipelineCache {
            self.cache.clone()
        }

        pub(crate) fn mark_dirty(&self) {
            self.coordinator.mark_dirty();
        }

        pub(crate) fn has_pending(&self) -> bool {
            self.coordinator.has_pending()
        }

        pub(crate) fn coordinator(&self) -> Arc<SaveCoordinator> { Arc::clone(&self.coordinator) }

        /// Returns the lightweight `(key, coordinator)` handle so callers can spawn the async
        /// save worker after releasing the device-cache mutex.
        pub(crate) fn save_handle(&self) -> ([u8; 32], Arc<SaveCoordinator>) {
            (self.key, Arc::clone(&self.coordinator))
        }

        /// Spawns a single background save worker when new pipelines were compiled and a valid
        /// cache directory is resolved. `snapshot` retrieves a fresh `PipelineCache::get_data()`
        /// blob via a weak device-cache reference so no strong GPU handles are held across I/O.
        pub(crate) fn flush_async(
            key: [u8; 32],
            coordinator: Arc<SaveCoordinator>,
            snapshot: impl Fn() -> Option<Vec<u8>> + Send + 'static,
        ) {
            if !coordinator.has_pending() || !disk_cache_enabled() { return; }
            let Some(dir) = platform_cache_dir() else { return; };
            let Some(first_gen) = coordinator.try_begin_spawn() else { return; };
            let policy = platform_prune_policy();
            let thread_coord = Arc::clone(&coordinator);
            let spawn = std::thread::Builder::new().name("rune-vk-cache-save".into()).spawn(move || {
                let coordinator = thread_coord;
                let mut guard = FlushGuard { coordinator: Arc::clone(&coordinator), armed: true };
                let mut current = Some(first_gen);
                while let Some(gen_id) = current {
                    if coordinator.is_shutdown() { return; }
                    let Some(bytes) = snapshot() else {
                        current = coordinator.finish_step(gen_id, None);
                        continue;
                    };
                    if coordinator.is_shutdown() { return; }
                    let persisted = sync_cache_payload(&dir, &key, &bytes, policy, &coordinator);
                    current = coordinator.finish_step(gen_id, persisted);
                }
                guard.armed = false;
            });
            coordinator.finish_spawn(spawn.ok());
        }
    }
}

#[cfg(any(target_os = "android", target_os = "linux"))]
pub(crate) use runtime::DeviceDiskCache;

#[cfg(test)]
#[path = "vulkan_cache_tests.rs"]
mod tests;
