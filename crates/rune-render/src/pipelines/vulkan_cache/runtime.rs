//! Live `wgpu::PipelineCache` handle management and background save thread for Android, Linux
//! desktop (Vulkan), and macOS (`MTLBinaryArchive`).

#[cfg(any(target_os = "macos", test))]
use std::fs::{self, OpenOptions};
#[cfg(any(target_os = "macos", test))]
use std::io::Read;
#[cfg(target_os = "macos")]
use std::io::{self, Write};
#[cfg(any(target_os = "macos", test))]
use std::path::Path;
use std::path::PathBuf;
#[cfg(target_os = "macos")]
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};

#[cfg(not(target_os = "macos"))]
use super::sync_cache_payload_with_prefix;
use super::{
    BeginSpawn, CacheHandleEffect, CacheHandleEvent, CacheHandleState, CacheKeyInput, EnvOverride,
    FinishSpawnAction, FinishStep, PrunePolicy, ReleaseDecision, SaveCoordinator, SyncOutcome,
    cache_file_path_in_dir_with_prefix, compute_cache_key, parse_env_override, read_cache_file,
    should_open_disk_cache, step_cache_handle,
};

#[cfg(target_os = "macos")]
const METAL_BYTES_MAGIC: &[u8; 8] = b"RUNEMPC1";
#[cfg(any(target_os = "macos", test))]
const METAL_DIRECT_MAGIC: &[u8; 8] = b"RUNEMPF1";
#[cfg(target_os = "macos")]
const METAL_EPOCH_PROBE_MAGIC: &[u8; 8] = b"RUNEMPE1";
#[cfg(any(target_os = "macos", test))]
const METAL_SIDECAR_LEN: usize = 8 + 32 + 8 + 32;
#[cfg(target_os = "macos")]
static NEXT_METAL_CACHE_ID: AtomicU64 = AtomicU64::new(1);
#[cfg(target_os = "macos")]
static NEXT_METAL_TMP_SEQ: AtomicU64 = AtomicU64::new(0);

fn pipeline_cache_env_override() -> EnvOverride {
    static OVERRIDE: OnceLock<EnvOverride> = OnceLock::new();
    *OVERRIDE.get_or_init(|| parse_env_override(rune_core::env::var("RUNE_PIPELINE_CACHE").as_deref()))
}

#[cfg(target_os = "linux")]
fn nvidia_gl_cache_env() -> Option<&'static str> {
    static VALUE: OnceLock<Option<Box<str>>> = OnceLock::new();
    VALUE.get_or_init(|| rune_core::env::var("__GL_SHADER_DISK_CACHE").map(String::into_boxed_str)).as_deref()
}

#[cfg(not(target_os = "linux"))]
fn nvidia_gl_cache_env() -> Option<&'static str> { None }

#[cfg(target_os = "android")]
fn current_app_identity() -> Option<&'static str> { None }

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn current_app_identity() -> Option<&'static str> {
    static APP_ID: OnceLock<Option<Box<str>>> = OnceLock::new();
    APP_ID
        .get_or_init(|| {
            let exe = std::env::current_exe().ok()?;
            let resolved = std::fs::canonicalize(&exe).unwrap_or(exe);
            super::app_identity_from_exe_path(&resolved).map(String::into_boxed_str)
        })
        .as_deref()
}

#[cfg(target_os = "android")]
pub fn platform_cache_dir() -> Option<PathBuf> {
    super::android_vulkan_cache_dir().map(|dir| dir.join(super::ANDROID_CACHE_SUBDIR))
}

#[cfg(target_os = "linux")]
pub fn platform_cache_dir() -> Option<PathBuf> {
    static CACHE_DIR: OnceLock<Option<PathBuf>> = OnceLock::new();
    CACHE_DIR
        .get_or_init(|| {
            let xdg = rune_core::env::var("XDG_CACHE_HOME");
            let home = rune_core::env::var("HOME");
            super::resolve_linux_cache_dir(xdg.as_deref(), home.as_deref())
        })
        .clone()
}

#[cfg(target_os = "macos")]
pub fn platform_cache_dir() -> Option<PathBuf> {
    static CACHE_DIR: OnceLock<Option<PathBuf>> = OnceLock::new();
    CACHE_DIR
        .get_or_init(|| {
            let home = rune_core::env::var("HOME");
            super::resolve_macos_cache_dir(home.as_deref())
        })
        .clone()
}

#[cfg(target_os = "android")]
const fn platform_prune_policy() -> PrunePolicy { PrunePolicy::Private }
#[cfg(target_os = "linux")]
const fn platform_prune_policy() -> PrunePolicy { PrunePolicy::Shared { max_bins: super::LINUX_MAX_CACHE_FILES } }
#[cfg(target_os = "macos")]
const fn platform_prune_policy() -> PrunePolicy { PrunePolicy::Shared { max_bins: super::MACOS_MAX_CACHE_FILES } }

#[cfg(not(target_os = "macos"))]
const fn platform_file_prefix() -> &'static str { super::VULKAN_FILE_PREFIX }

const fn platform_cache_label() -> &'static str {
    if cfg!(target_os = "macos") { "rune-mtl-pipeline-cache" } else { "rune-vk-pipeline-cache" }
}

const fn platform_save_thread_name() -> &'static str {
    if cfg!(target_os = "macos") { "rune-mtl-cache-save" } else { "rune-vk-cache-save" }
}

fn current_shader_fingerprint() -> &'static str {
    static FINGERPRINT: OnceLock<Box<str>> = OnceLock::new();
    FINGERPRINT
        .get_or_init(|| {
            let mut h = rune_core::blake3::Hasher::new();
            h.update(env!("CARGO_PKG_VERSION").as_bytes());
            h.update(&[0]);
            #[cfg(any(target_os = "android", target_os = "linux"))]
            h.update(crate::vulkan_shader_fingerprint().as_bytes());
            #[cfg(target_os = "macos")]
            {
                use crate::uber_wgsl;
                for part in [
                    uber_wgsl::WINDFOIL_BLAKE3,
                    uber_wgsl::CLASSIC_BLAKE3,
                    uber_wgsl::GLYPH_COMPACT,
                    uber_wgsl::GLYPH_COMPACT_UNFADED,
                    uber_wgsl::GLYPH_COMPACT_LCD,
                    uber_wgsl::GLYPH_COMPACT_LCD_UNFADED,
                    uber_wgsl::GLYPH_LCD_ATLAS,
                    uber_wgsl::LAYER_BLUR,
                    uber_wgsl::BLUR_ATLAS,
                    uber_wgsl::BLUR_ATLAS_COMPOSITE,
                    uber_wgsl::BACKDROP_BLUR,
                    uber_wgsl::BACKDROP_COMPOSITE,
                    uber_wgsl::SURFACE_ALPHA,
                ] {
                    h.update(&(part.len() as u64).to_le_bytes());
                    h.update(part.as_bytes());
                }
            }
            Box::from(h.finalize().to_hex().as_str())
        })
        .as_ref()
}

#[cfg(any(target_os = "android", target_os = "linux"))]
#[allow(unsafe_code)]
fn backend_device_props(adapter: &rune_gpu::Adapter) -> (u32, u32, [u8; 16]) {
    // SAFETY: borrows the Vulkan HAL adapter only to copy its immutable
    // `VkPhysicalDeviceProperties` value (API version, driver version, pipeline cache UUID).
    if let Some(hal) = unsafe { adapter.as_hal::<rune_gpu::hal::api::Vulkan>() } {
        let p = hal.physical_device_capabilities().properties();
        return (p.api_version, p.driver_version, p.pipeline_cache_uuid);
    }
    (0, 0, [0u8; 16])
}

#[cfg(target_os = "macos")]
fn backend_device_props(_adapter: &rune_gpu::Adapter) -> (u32, u32, [u8; 16]) {
    // Rune's native Metal cache header (`RUNEMPC1`) additionally keys the `MTLBinaryArchive`
    // payload on `MTLDevice::name` and `NSProcessInfo::operatingSystemVersionString`.
    (0, 0, [0u8; 16])
}

#[allow(unsafe_code)]
fn create_wgpu_pipeline_cache(device: &rune_gpu::Device, data: Option<&[u8]>) -> rune_gpu::PipelineCache {
    // SAFETY: `Features::PIPELINE_CACHE` was verified in `DeviceDiskCache::open`. On Vulkan
    // `data` passed `RUNEVPC1` regular-file/`O_NOFOLLOW`/magic/key/length/BLAKE3 checks; on macOS
    // the 80-byte `RUNEMPF1` sidecar passed those checks while the `.metalar` target passed O(1)
    // `symlink_metadata`/`O_NOFOLLOW | O_NONBLOCK`/`fstat` regular-file + exact-length + 4-byte
    // `MTLB`/`MTLA` header checks and `MTLBinaryArchive` validates full binary integrity on open.
    // `fallback: true` recovers cleanly to an empty cache on any driver/archive rejection.
    unsafe {
        device.create_pipeline_cache(&rune_gpu::PipelineCacheDescriptor { label: Some(platform_cache_label()), data, fallback: true })
    }
}

/// Whether a caller is borrowing the cache for a single internal compile or cloning it externally.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AcquireMode {
    /// Short-lived internal `PipelineCacheGuard` compile borrow (`active_borrows`).
    InternalBorrow,
    /// Long-lived external clone (`Gpu::pipeline_cache` / `Frame::pipeline_cache`; `pinned_external`).
    ExternalPin,
}

/// Outcome of installing a lazily reopened `wgpu::PipelineCache` into [`DeviceDiskCache`].
pub enum InstallReopenedResult {
    /// Installed (or adopted an already-open handle); drop `discard` (if any) outside the lock.
    Installed {
        cache: rune_gpu::PipelineCache,
        coordinator: Arc<SaveCoordinator>,
        discard: Option<rune_gpu::PipelineCache>,
    },
    /// A newer disk save completed while reopening; drop `discard` outside the lock and re-read.
    RetryStale { discard: rune_gpu::PipelineCache, key: [u8; 32], reopen_gen: u64 },
}

/// Action returned by [`DeviceDiskCache::request_release`] for the caller to run outside `store`.
pub enum DiskReleaseAction {
    /// Nothing to drop or flush (already released, pinned, deferred to in-flight save, or shutting down).
    None,
    /// Transitioned `Open -> Released`; drop this `wgpu::PipelineCache` outside the store lock.
    DropOutsideLock(rune_gpu::PipelineCache),
    /// Unsaved pipelines exist; kick off an async flush that releases the handle for `ticket`.
    FlushThenRelease([u8; 32], Arc<SaveCoordinator>, u64),
}

#[cfg(target_os = "macos")]
const METALAR_ORPHAN_GRACE: std::time::Duration = std::time::Duration::from_secs(60);

/// Reopened `wgpu::PipelineCache` handle and associated disk-verification metadata.
pub struct ReopenedHandle {
    pub cache: rune_gpu::PipelineCache,
    pub loaded_hash: Option<[u8; 32]>,
    pub loaded_from_disk: bool,
    #[cfg(target_os = "macos")]
    pub metal_epoch_probe: Option<rune_gpu::PipelineCache>,
    #[cfg(target_os = "macos")]
    pub metal_legacy_migrate: bool,
}

#[cfg(target_os = "macos")]
fn metal_archive_path(dir: &Path, key: &[u8; 32]) -> PathBuf {
    dir.join(format!("{}{}.metalar", super::METAL_FILE_PREFIX, super::KeyHexPrefix(key)))
}

/// Parses an 80-byte `RUNEMPF1` sidecar payload into `(metal_key, raw_len)`.
///
/// Rejects malformed length, bad magic, an all-zero `metal_key`, or an out-of-bounds `raw_len`.
#[cfg(any(target_os = "macos", test))]
fn parse_metal_direct_sidecar(payload: &[u8]) -> Option<(&[u8; 32], u64)> {
    if payload.len() != METAL_SIDECAR_LEN || !payload.starts_with(METAL_DIRECT_MAGIC) {
        return None;
    }
    let metal_key: &[u8; 32] = payload[8..40].try_into().ok()?;
    if metal_key.iter().all(|&b| b == 0) {
        return None;
    }
    let raw_len = u64::from_le_bytes(payload[40..48].try_into().ok()?);
    if raw_len == 0 || raw_len > super::MAX_CACHE_BYTES as u64 {
        return None;
    }
    Some((metal_key, raw_len))
}

/// Validates a persisted `.metalar` file in O(1) (`symlink_metadata`, `O_NOFOLLOW | O_NONBLOCK`
/// open, `fstat` regular-file + exact-length check, and a 4-byte `MTLB`/`MTLA` header magic read)
/// without synchronously reading or BLAKE3-hashing the rest of the archive payload.
///
/// `MTLBinaryArchive` validates full binary integrity when opening the URL, and `fallback: true`
/// recovers cleanly to an empty archive if on-disk bytes were corrupted.
#[cfg(any(target_os = "macos", test))]
fn verify_direct_metalar(path: &Path, metal_key: &[u8; 32], expected_len: u64) -> bool {
    use std::os::unix::fs::OpenOptionsExt;
    if metal_key.iter().all(|&b| b == 0)
        || expected_len < 4
        || expected_len > super::MAX_CACHE_BYTES as u64
    {
        return false;
    }
    let Ok(link_meta) = fs::symlink_metadata(path) else {
        return false;
    };
    if !link_meta.file_type().is_file() {
        return false;
    }
    let Ok(mut file) = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
    else {
        return false;
    };
    let Ok(meta) = file.metadata() else {
        return false;
    };
    if !meta.file_type().is_file() || meta.len() != expected_len {
        return false;
    }
    let mut header = [0u8; 4];
    file.read_exact(&mut header).is_ok() && matches!(&header, b"MTLB" | b"MTLA")
}

#[cfg(target_os = "macos")]
fn encode_metal_direct_desc(cache_id: u64, target: Option<(&[u8; 32], &Path)>) -> Vec<u8> {
    let path_bytes = target.and_then(|(_, p)| p.to_str().map(str::as_bytes));
    let mut out = Vec::with_capacity(17 + path_bytes.map_or(0, |b| 32 + b.len()));
    out.extend_from_slice(METAL_DIRECT_MAGIC);
    out.extend_from_slice(&cache_id.to_le_bytes());
    if let (Some((metal_key, _)), Some(pb)) = (target, path_bytes) {
        out.push(1);
        out.extend_from_slice(metal_key);
        out.extend_from_slice(pb);
    } else {
        out.push(0);
    }
    out
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
fn create_metal_epoch_probe(device: &rune_gpu::Device, cache_id: u64) -> Option<rune_gpu::PipelineCache> {
    if cache_id == 0 {
        return None;
    }
    let mut probe = [0u8; 16];
    probe[..8].copy_from_slice(METAL_EPOCH_PROBE_MAGIC);
    probe[8..16].copy_from_slice(&cache_id.to_le_bytes());
    // SAFETY: `RUNEMPE1` returns a lightweight handle holding only `Arc<AtomicU64>` (zero Metal resources).
    let handle = unsafe {
        device.create_pipeline_cache(&rune_gpu::PipelineCacheDescriptor { label: None, data: Some(&probe), fallback: true })
    };
    handle.get_data().filter(|b| b.len() == 8).map(|_| handle)
}

#[cfg(target_os = "macos")]
fn read_metal_epoch(probe: &rune_gpu::PipelineCache) -> Option<u64> {
    Some(u64::from_le_bytes(probe.get_data()?.try_into().ok()?))
}

#[cfg(target_os = "macos")]
fn write_raw_metalar_atomic(dir: &Path, key: &[u8; 32], raw: &[u8]) -> io::Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    fs::create_dir_all(dir)?;
    let final_path = metal_archive_path(dir, key);
    let seq = NEXT_METAL_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_path = dir.join(format!(
        "{}{}-{}-{seq}.metalar.tmp",
        super::METAL_FILE_PREFIX,
        super::KeyHexPrefix(key),
        std::process::id(),
    ));
    let res = (|| -> io::Result<()> {
        let mut f = OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp_path)?;
        f.write_all(raw)?;
        f.flush()
    })();
    if let Err(err) = res.and_then(|()| fs::rename(&tmp_path, &final_path)) {
        drop(fs::remove_file(&tmp_path));
        return Err(err);
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn prune_orphan_metalars(dir: &Path, keep_key: &[u8; 32]) {
    let Ok(entries) = fs::read_dir(dir) else { return };
    let keep_name = format!("{}{}.metalar", super::METAL_FILE_PREFIX, super::KeyHexPrefix(keep_key));
    let (now, current_pid) = (rune_core::time::system_now(), std::process::id());
    let mut live_stems: Vec<String> = Vec::new();
    let mut metalars: Vec<(String, PathBuf, Option<std::time::SystemTime>)> = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else { continue };
        if !name_str.starts_with(super::METAL_FILE_PREFIX) {
            continue;
        }
        if let Some(stem) = name_str.strip_suffix(".bin") {
            live_stems.push(stem.to_owned());
        } else if let Some(rest) = name_str.strip_prefix(super::METAL_FILE_PREFIX).and_then(|s| s.strip_suffix(".tmp")) {
            // Preserve any stem with an in-flight `.tmp` or `.metalar.tmp` save; prune expired foreign `.metalar.tmp`.
            let inner = rest.strip_suffix(".metalar").unwrap_or(rest);
            let mut parts = inner.split('-');
            if let (Some(key_hex), Some(pid), Some(_), None) = (parts.next(), parts.next(), parts.next(), parts.next()) {
                live_stems.push(format!("{}{key_hex}", super::METAL_FILE_PREFIX));
                if rest.ends_with(".metalar")
                    && pid.parse::<u32>().is_ok_and(|p| p != current_pid)
                    && entry
                        .metadata()
                        .and_then(|m| m.modified())
                        .is_ok_and(|m| super::storage::is_expired_orphan_tmp(m, now, super::TMP_ORPHAN_AGE))
                {
                    drop(fs::remove_file(entry.path()));
                }
            }
        } else if name_str != keep_name && let Some(stem) = name_str.strip_suffix(".metalar") {
            let modified = entry.metadata().and_then(|m| m.modified()).ok();
            metalars.push((stem.to_owned(), entry.path(), modified));
        }
    }
    for (stem, path, modified) in metalars {
        if live_stems.iter().any(|s| s == &stem) || dir.join(format!("{stem}.bin")).exists() {
            continue;
        }
        if modified.is_some_and(|m| super::storage::is_expired_orphan_tmp(m, now, METALAR_ORPHAN_GRACE)) {
            drop(fs::remove_file(path));
        }
    }
}

#[cfg(target_os = "macos")]
fn sync_metal_cache_payload(
    dir: &Path,
    key: &[u8; 32],
    bytes: &[u8],
    policy: PrunePolicy,
    coordinator: &SaveCoordinator,
) -> SyncOutcome {
    if bytes.is_empty() {
        return SyncOutcome::Cleared;
    }
    if bytes.len() > super::MAX_CACHE_BYTES {
        drop(fs::remove_file(cache_file_path_in_dir_with_prefix(dir, super::METAL_FILE_PREFIX, key)));
        drop(fs::remove_file(metal_archive_path(dir, key)));
        coordinator.clear_last_hash();
        return SyncOutcome::Cleared;
    }
    let full_hash = *rune_core::blake3::hash(bytes).as_bytes();
    if !coordinator.should_write(&full_hash) {
        return SyncOutcome::Persisted { hash: full_hash, wrote_disk: false };
    }
    let Some(rest) = bytes.strip_prefix(METAL_BYTES_MAGIC.as_slice()) else {
        return SyncOutcome::Failed;
    };
    if rest.len() <= 32 {
        return SyncOutcome::Failed;
    }
    let (metal_key, raw_metalar) = rest.split_at(32);
    if write_raw_metalar_atomic(dir, key, raw_metalar).is_err() {
        return SyncOutcome::Failed;
    }
    let raw_hash = rune_core::blake3::hash(raw_metalar);
    let mut sidecar = [0u8; METAL_SIDECAR_LEN];
    sidecar[..8].copy_from_slice(METAL_DIRECT_MAGIC);
    sidecar[8..40].copy_from_slice(metal_key);
    sidecar[40..48].copy_from_slice(&(raw_metalar.len() as u64).to_le_bytes());
    sidecar[48..80].copy_from_slice(raw_hash.as_bytes());
    match super::storage::write_cache_file_atomic_in_dir_with_prefix(dir, super::METAL_FILE_PREFIX, key, &sidecar, policy) {
        Ok(_) => { prune_orphan_metalars(dir, key); SyncOutcome::Persisted { hash: full_hash, wrote_disk: true } }
        Err(_) => SyncOutcome::Failed,
    }
}

/// Per-device persistent `wgpu::PipelineCache` paired with its persistence key and async save
/// coordinator. Held inside `DevicePipelineCache`'s store so device drop or loss releases the
/// `wgpu::PipelineCache` handle before `wgpu::Device` drops, and `give_back()` / `clear_for_park()`
/// releases the handle after flushing until another pipeline compiles lazily.
pub struct DeviceDiskCache {
    handle: CacheHandleState<rune_gpu::PipelineCache>,
    key: [u8; 32],
    coordinator: Arc<SaveCoordinator>,
    loaded_from_disk: bool,
    #[cfg(target_os = "macos")]
    metal_epoch_probe: Option<rune_gpu::PipelineCache>,
    #[cfg(target_os = "macos")]
    metal_observed_epoch: AtomicU64,
}

struct FlushGuard {
    coordinator: Arc<SaveCoordinator>,
    armed: bool,
}

impl Drop for FlushGuard {
    fn drop(&mut self) {
        if self.armed {
            self.coordinator.abort_flush();
        }
    }
}

impl DeviceDiskCache {
    /// Opens or initializes the persistent `wgpu::PipelineCache` for `(adapter, device)`.
    pub fn open(adapter: &rune_gpu::Adapter, device: &rune_gpu::Device) -> Option<Self> {
        let env_override = pipeline_cache_env_override();
        let api_enabled = super::pipeline_cache_enabled();
        if matches!(env_override, EnvOverride::ForceOff)
            || (matches!(env_override, EnvOverride::Default) && !api_enabled)
        {
            return None;
        }
        let info = adapter.get_info();
        let expected_backend = if cfg!(target_os = "macos") { rune_gpu::Backend::Metal } else { rune_gpu::Backend::Vulkan };
        if info.backend != expected_backend || !device.features().contains(rune_gpu::Features::PIPELINE_CACHE) {
            return None;
        }
        let gl_cache = nvidia_gl_cache_env();
        if !should_open_disk_cache(env_override, api_enabled, cfg!(target_os = "linux"), info.vendor, &info.driver, &info.driver_info, gl_cache) {
            return None;
        }
        let (api_version, driver_version, pipeline_cache_uuid) = backend_device_props(adapter);
        let key = compute_cache_key(&CacheKeyInput {
            vendor: info.vendor, device: info.device, name: &info.name, driver: &info.driver,
            driver_info: &info.driver_info, api_version, driver_version, pipeline_cache_uuid,
            ptr_width: std::mem::size_of::<usize>() as u8,
            shader_fingerprint: current_shader_fingerprint(), app_id: current_app_identity(),
        });
        let reopened = Self::reopen_handle(device, &key);
        let coordinator = Arc::new(SaveCoordinator::new(reopened.loaded_hash));
        #[cfg(target_os = "macos")]
        if reopened.metal_legacy_migrate {
            coordinator.mark_dirty();
        }
        Some(Self {
            handle: CacheHandleState::Open(reopened.cache),
            key,
            coordinator,
            loaded_from_disk: reopened.loaded_from_disk,
            #[cfg(target_os = "macos")]
            metal_epoch_probe: reopened.metal_epoch_probe,
            #[cfg(target_os = "macos")]
            metal_observed_epoch: AtomicU64::new(0),
        })
    }

    /// Loads the persisted cache (direct `.metalar` URL on macOS, `vk-*.bin` on Vulkan) and opens
    /// a fresh `wgpu::PipelineCache` outside all locks.
    pub fn reopen_handle(device: &rune_gpu::Device, key: &[u8; 32]) -> ReopenedHandle {
        #[cfg(target_os = "macos")]
        {
            let cache_id = NEXT_METAL_CACHE_ID.fetch_add(1, Ordering::Relaxed);
            if let Some(dir) = platform_cache_dir()
                && let Some((payload, _)) = read_cache_file(
                    &cache_file_path_in_dir_with_prefix(&dir, super::METAL_FILE_PREFIX, key),
                    key,
                )
            {
                if payload.starts_with(METAL_DIRECT_MAGIC) {
                    let archive_path = metal_archive_path(&dir, key);
                    let target = parse_metal_direct_sidecar(&payload)
                        .filter(|&(metal_key, raw_len)| {
                            verify_direct_metalar(&archive_path, metal_key, raw_len)
                        })
                        .map(|(metal_key, _)| (metal_key, archive_path.as_path()));
                    let loaded_from_disk = target.is_some();
                    let desc = encode_metal_direct_desc(cache_id, target);
                    let cache = create_wgpu_pipeline_cache(device, Some(&desc));
                    let metal_epoch_probe = create_metal_epoch_probe(device, cache_id);
                    return ReopenedHandle { cache, loaded_hash: None, loaded_from_disk, metal_epoch_probe, metal_legacy_migrate: false };
                }
                // Legacy `RUNEMPC1` `.bin`: leave `loaded_hash: None` and trigger one-time migration
                // to the direct `.metalar` + 160 B sidecar format so later launches avoid `/tmp`.
                return ReopenedHandle { cache: create_wgpu_pipeline_cache(device, Some(&payload)), loaded_hash: None, loaded_from_disk: !payload.is_empty(), metal_epoch_probe: None, metal_legacy_migrate: true };
            }
            let desc = encode_metal_direct_desc(cache_id, None);
            let cache = create_wgpu_pipeline_cache(device, Some(&desc));
            let metal_epoch_probe = create_metal_epoch_probe(device, cache_id);
            ReopenedHandle { cache, loaded_hash: None, loaded_from_disk: false, metal_epoch_probe, metal_legacy_migrate: false }
        }
        #[cfg(not(target_os = "macos"))]
        {
            let prefix = platform_file_prefix();
            let loaded = platform_cache_dir().and_then(|dir| {
                read_cache_file(&cache_file_path_in_dir_with_prefix(&dir, prefix, key), key)
            });
            let (initial_data, initial_hash) = match loaded {
                Some((bytes, hash)) => (Some(bytes), Some(hash)),
                None => (None, None),
            };
            let loaded_from_disk = initial_data.as_ref().is_some_and(|b| !b.is_empty());
            ReopenedHandle { cache: create_wgpu_pipeline_cache(device, initial_data.as_deref()), loaded_hash: initial_hash, loaded_from_disk }
        }
    }

    /// Attempts to acquire the live `wgpu::PipelineCache` handle; returns `Err((key, reopen_gen))`
    /// when `Released` so the caller can reopen outside locks via [`Self::reopen_handle`].
    pub fn try_acquire(
        &mut self,
        mode: AcquireMode,
    ) -> Result<(rune_gpu::PipelineCache, Arc<SaveCoordinator>), ([u8; 32], u64)> {
        match step_cache_handle(&mut self.handle, CacheHandleEvent::Acquire) {
            CacheHandleEffect::Use { handle, .. } => {
                match mode {
                    AcquireMode::InternalBorrow => self.coordinator.begin_borrow(),
                    AcquireMode::ExternalPin => self.coordinator.pin_external(),
                }
                Ok((handle, Arc::clone(&self.coordinator)))
            }
            CacheHandleEffect::Reopen => Err((self.key, self.coordinator.reopen_gen())),
            _ => unreachable!("Acquire only yields Use or Reopen"),
        }
    }

    /// Installs a handle reopened outside locks, rejecting stale reads if a newer disk save
    /// bumped `reopen_gen` in the meantime.
    pub fn install_reopened(
        &mut self,
        reopened: ReopenedHandle,
        observed_reopen_gen: u64,
        mode: AcquireMode,
    ) -> InstallReopenedResult {
        let current_reopen_gen = self.coordinator.reopen_gen();
        let stale = current_reopen_gen != observed_reopen_gen;
        match step_cache_handle(
            &mut self.handle,
            CacheHandleEvent::InstallReopened { handle: reopened.cache, stale },
        ) {
            CacheHandleEffect::Use { handle, discard } => {
                if discard.is_none() {
                    self.loaded_from_disk = reopened.loaded_from_disk;
                    #[cfg(target_os = "macos")]
                    {
                        self.metal_epoch_probe = reopened.metal_epoch_probe;
                        self.metal_observed_epoch.store(0, Ordering::Release);
                    }
                    self.coordinator.note_reopened(
                        reopened.loaded_hash,
                        observed_reopen_gen,
                        matches!(mode, AcquireMode::ExternalPin),
                    );
                    #[cfg(target_os = "macos")]
                    if reopened.metal_legacy_migrate {
                        self.coordinator.mark_dirty();
                    }
                } else {
                    match mode {
                        AcquireMode::InternalBorrow => self.coordinator.begin_borrow(),
                        AcquireMode::ExternalPin => self.coordinator.pin_external(),
                    }
                }
                InstallReopenedResult::Installed { cache: handle, coordinator: Arc::clone(&self.coordinator), discard }
            }
            CacheHandleEffect::RetryReopen { discard } => {
                InstallReopenedResult::RetryStale { discard, key: self.key, reopen_gen: current_reopen_gen }
            }
            _ => unreachable!("InstallReopened only yields Use or RetryReopen"),
        }
    }

    /// Returns a clone of the handle only if currently `Open` (used by the background save worker,
    /// which never reopens a released handle).
    pub fn snapshot_if_open(&self) -> Option<rune_gpu::PipelineCache> {
        match &self.handle {
            CacheHandleState::Open(pc) => Some(pc.clone()),
            CacheHandleState::Released => None,
        }
    }

    pub fn is_handle_open(&self) -> bool { matches!(self.handle, CacheHandleState::Open(_)) }
    pub fn has_loaded_blob(&self) -> bool { self.loaded_from_disk }
    pub fn mark_dirty(&self) { self.coordinator.mark_dirty(); }
    pub fn has_pending(&self) -> bool { self.coordinator.has_pending() }
    pub fn coordinator(&self) -> Arc<SaveCoordinator> { Arc::clone(&self.coordinator) }
    pub fn save_handle(&self) -> ([u8; 32], Arc<SaveCoordinator>) { (self.key, Arc::clone(&self.coordinator)) }

    /// Syncs `SaveCoordinator` against live macOS `MTLBinaryArchive` additions (including lazy
    /// `XrSpecializer` specializations compiled at draw time) without needing `&wgpu::Device`.
    /// Returns `true` if a live Metal probe answered (so callers know dirtying is exact).
    pub fn sync_metal_epoch(&self) -> bool {
        #[cfg(target_os = "macos")]
        if let Some(probe) = &self.metal_epoch_probe
            && let Some(epoch) = read_metal_epoch(probe)
        {
            let prev = self.metal_observed_epoch.fetch_max(epoch, Ordering::AcqRel);
            if epoch > prev {
                self.mark_dirty();
            }
            return true;
        }
        false
    }

    /// Marks the cache dirty only when a pipeline was actually compiled/added to the archive.
    /// On macOS `MTLBinaryArchive`, 100% `FailOnBinaryArchiveMiss` hits leave `added_count`
    /// unchanged so warm launches spawn zero background save threads.
    pub fn note_compiled(&self) {
        if !self.sync_metal_epoch() {
            self.mark_dirty();
        }
    }

    /// Requests releasing the `wgpu::PipelineCache` handle on `give_back()` / `clear_for_park()`.
    pub fn request_release(&mut self) -> DiskReleaseAction {
        if matches!(self.handle, CacheHandleState::Released) {
            return DiskReleaseAction::None;
        }
        self.sync_metal_epoch();
        match self.coordinator.request_release() {
            ReleaseDecision::ReleaseNow => match step_cache_handle(&mut self.handle, CacheHandleEvent::Release { can_release_now: true }) {
                CacheHandleEffect::DropOutsideLock(pc) => {
                    #[cfg(target_os = "macos")] { self.metal_epoch_probe = None; }
                    DiskReleaseAction::DropOutsideLock(pc)
                }
                _ => DiskReleaseAction::None,
            },
            ReleaseDecision::FlushThenRelease { ticket } => {
                let (key, coord) = self.save_handle();
                DiskReleaseAction::FlushThenRelease(key, coord, ticket)
            }
            ReleaseDecision::DeferredToInFlightSave | ReleaseDecision::Pinned | ReleaseDecision::ShuttingDown => {
                DiskReleaseAction::None
            }
        }
    }

    /// Releases the `wgpu::PipelineCache` handle after a save drained, only if `ticket` is still
    /// current (no new borrow, external pin, or `mark_dirty` intervened).
    pub fn release_for_ticket(&mut self, ticket: u64) -> Option<rune_gpu::PipelineCache> {
        self.sync_metal_epoch();
        if !self.coordinator.can_release_for_ticket(ticket) { return None; }
        match step_cache_handle(&mut self.handle, CacheHandleEvent::SaveDrained) {
            CacheHandleEffect::DropOutsideLock(pc) => {
                #[cfg(target_os = "macos")] { self.metal_epoch_probe = None; }
                Some(pc)
            }
            _ => None,
        }
    }

    /// Spawns a single background save worker when new pipelines were compiled and a valid
    /// cache directory is resolved.
    pub fn flush_async_with_release(
        key: [u8; 32],
        coordinator: Arc<SaveCoordinator>,
        release_ticket: Option<u64>,
        snapshot: impl Fn() -> Option<Vec<u8>> + Send + Sync + 'static,
        on_release: impl Fn(u64) + Send + Sync + 'static,
    ) {
        let cache_dir = (!matches!(pipeline_cache_env_override(), EnvOverride::ForceOff))
            .then(platform_cache_dir)
            .flatten();
        let Some(dir) = cache_dir else {
            if let Some(ticket) = release_ticket && coordinator.clear_unpersistable_dirty(ticket) { on_release(ticket); }
            return;
        };
        let policy = platform_prune_policy();
        let (snapshot, on_release) = (Arc::new(snapshot), Arc::new(on_release));
        let mut pending_release = release_ticket;
        loop {
            let (first_gen, prev_worker) = match coordinator.try_begin_spawn_for(pending_release) {
                BeginSpawn::Spawn { gen_id, prev_worker } => (gen_id, prev_worker),
                BeginSpawn::AlreadyCleanRelease(ticket) => { on_release(ticket); return; }
                BeginSpawn::Skip => return,
            };
            // Join any previously finished worker BEFORE spawning the next worker or clearing
            // `Spawning`, so `shutdown_and_join` never returns while an earlier worker is exiting.
            if let Some(prev) = prev_worker {
                prev.join().ok();
            }
            if coordinator.is_shutdown() {
                coordinator.finish_spawn(None);
                return;
            }
            let (thread_coord, thread_dir, thread_snap, thread_rel) =
                (Arc::clone(&coordinator), dir.clone(), Arc::clone(&snapshot), Arc::clone(&on_release));
            let spawn = std::thread::Builder::new().name(platform_save_thread_name().into()).spawn(move || {
                let coordinator = thread_coord;
                let mut guard = FlushGuard { coordinator: Arc::clone(&coordinator), armed: true };
                let mut current = Some(first_gen);
                while let Some(gen_id) = current {
                    if coordinator.is_shutdown() {
                        return;
                    }
                    let outcome = match thread_snap() {
                        Some(bytes) => {
                            if coordinator.is_shutdown() {
                                return;
                            }
                            #[cfg(target_os = "macos")]
                            {
                                sync_metal_cache_payload(&thread_dir, &key, &bytes, policy, &coordinator)
                            }
                            #[cfg(not(target_os = "macos"))]
                            { sync_cache_payload_with_prefix(&thread_dir, platform_file_prefix(), &key, &bytes, policy, &coordinator) }
                        }
                        None => SyncOutcome::Failed,
                    };
                    match coordinator.finish_step_with_release(gen_id, outcome) {
                        FinishStep::Continue(next) => current = Some(next),
                        FinishStep::Done { release_ticket } => {
                            guard.armed = false;
                            if let Some(ticket) = release_ticket { thread_rel(ticket); }
                            return;
                        }
                    }
                }
                guard.armed = false;
            });
            match coordinator.finish_spawn(spawn.ok()) {
                FinishSpawnAction::Done => return,
                FinishSpawnAction::Release(ticket) => { on_release(ticket); return; }
                FinishSpawnAction::Respawn { release_ticket } => pending_release = release_ticket,
            }
        }
    }
}

#[cfg(test)]
#[path = "runtime_tests.rs"]
mod tests;
