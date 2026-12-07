//! Persistent wgpu Vulkan [`wgpu::PipelineCache`] storage for Android.
//!
//! Android Vulkan drivers (Mali, Adreno, llvmpipe/SwiftShader) typically leave compiled pipeline
//! persistence to the application. Serializing `wgpu::PipelineCache::get_data()` under the app's
//! private Android `cacheDir` and replaying it into `Device::create_pipeline_cache` with
//! `fallback: true` lets warm launches skip redundant SPIR-V -> ISA compilation inside
//! `Renderer::try_new`.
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
//! Reads verify regular-file metadata (never following symlinks), enforce a strict read bound
//! (`HEADER_LEN + MAX_CACHE_BYTES`), validate magic, key, exact length, and payload checksum, and
//! fall back cleanly to an empty cache on any mismatch or I/O error. Writes use a unique temp file
//! in the same directory with `create_new(true)` (mode `0o600` on Unix) followed by atomic
//! `rename`, then prune stale `vk-*.bin` files from older drivers or shader builds.
//!
//! The pure format, key, file I/O, and single-flight [`SaveCoordinator`] compile on every test
//! target so corruption, truncation, bounds, atomic replacement, and save coalescing are verified
//! off-device too.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

/// Subdirectory created under the Android app's `cacheDir`.
pub(crate) const CACHE_SUBDIR: &str = "rune-pipeline-cache";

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

/// Full cache file path under `base_cache_dir/rune-pipeline-cache/`.
pub(crate) fn cache_file_path(base_cache_dir: &Path, key: &[u8; 32]) -> PathBuf {
    base_cache_dir.join(CACHE_SUBDIR).join(cache_filename(key))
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
    let file = File::open(path).ok()?;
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

/// Validates a JNI-supplied cache directory path string before storing it.
pub(crate) fn validate_cache_dir(raw: &str) -> Option<PathBuf> {
    if raw.is_empty() || raw.contains('\0') {
        return None;
    }
    let path = PathBuf::from(raw);
    path.is_absolute().then_some(path)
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

fn is_stale_cache_entry(name: &str, keep_name: &str, current_pid: u32) -> bool {
    if name == keep_name {
        return false;
    }
    if name.starts_with("vk-") && name.ends_with(".bin") {
        return true;
    }
    if let Some(stem) = name.strip_prefix("vk-").and_then(|s| s.strip_suffix(".tmp")) {
        let mut parts = stem.split('-');
        let (Some(_key), Some(pid_str), Some(_seq), None) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            return false;
        };
        return pid_str.parse::<u32>().is_ok_and(|pid| pid != current_pid);
    }
    false
}

fn prune_stale_files(dir: &Path, keep_name: &str) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let current_pid = std::process::id();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if is_stale_cache_entry(name_str, keep_name, current_pid) {
            remove_file_quiet(&entry.path());
        }
    }
}

/// Persists `payload` atomically via a unique same-directory temporary file and `rename`, then
/// removes stale `vk-*.bin` files from prior shader/driver keys.
pub(crate) fn write_cache_file_atomic(
    base_cache_dir: &Path,
    key: &[u8; 32],
    payload: &[u8],
) -> io::Result<PathBuf> {
    let encoded = encode_cache(key, payload).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "pipeline cache payload is empty or exceeds MAX_CACHE_BYTES",
        )
    })?;
    let dir = base_cache_dir.join(CACHE_SUBDIR);
    fs::create_dir_all(&dir)?;

    let final_name = cache_filename(key);
    let final_path = dir.join(&final_name);
    let seq = NEXT_TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_name = format!("vk-{}-{}-{seq}.tmp", key_hex_prefix(key), std::process::id());
    let tmp_path = dir.join(tmp_name);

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
    prune_stale_files(&dir, &final_name);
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

#[cfg(target_os = "android")]
mod android_runtime {
    use std::path::PathBuf;
    use std::ptr;
    use std::sync::{Arc, Mutex, OnceLock};

    use jni_sys::{JNIEnv, jobject};

    use super::{
        CacheKeyInput, MAX_CACHE_BYTES, SaveCoordinator, cache_file_path, compute_cache_key,
        read_cache_file, validate_cache_dir, write_cache_file_atomic,
    };
    use crate::platform::android::bridge::{self, LocalRef};

    static CACHE_DIR: Mutex<Option<PathBuf>> = Mutex::new(None);
    static HAS_CACHE_DIR: std::sync::atomic::AtomicBool =
        std::sync::atomic::AtomicBool::new(false);

    pub(crate) fn set_cache_dir(path: PathBuf) {
        if !path.is_absolute() {
            return;
        }
        let mut slot = CACHE_DIR.lock().unwrap_or_else(|e| e.into_inner());
        if slot.is_none() {
            *slot = Some(path);
            HAS_CACHE_DIR.store(true, std::sync::atomic::Ordering::Release);
        }
    }

    fn has_cache_dir() -> bool {
        HAS_CACHE_DIR.load(std::sync::atomic::Ordering::Acquire)
    }

    pub(crate) fn cache_dir() -> Option<PathBuf> {
        CACHE_DIR.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Captures `view.getContext().getCacheDir().getAbsolutePath()` via standard Android SDK JNI
    /// methods during `RuneView`'s `nativeInit` (before the app's entry function runs).
    ///
    /// # Safety
    /// `env` must be a valid `JNIEnv*` for the current thread and `view` must be a valid
    /// `android.view.View` reference.
    #[allow(unsafe_code)]
    pub(crate) unsafe fn capture_cache_dir_from_view(env: *mut JNIEnv, view: jobject) {
        if env.is_null() || view.is_null() {
            return;
        }
        // SAFETY: caller upholds `env` and `view` validity; every JNI local reference is adopted
        // into `LocalRef` and every potential Java exception is cleared before returning.
        let path = unsafe {
            let get_class = match (**env).GetObjectClass {
                Some(f) => f,
                None => return,
            };
            let call_obj = match (**env).CallObjectMethodA {
                Some(f) => f,
                None => return,
            };
            let view_cls = LocalRef::adopt(env, get_class(env, view));
            if bridge::jni_clear_exception(env) || view_cls.obj().is_null() {
                return;
            }
            let get_ctx = bridge::method_id(
                env,
                view_cls.obj(),
                c"getContext",
                c"()Landroid/content/Context;",
            );
            if get_ctx.is_null() {
                return;
            }
            let ctx = LocalRef::adopt(env, call_obj(env, view, get_ctx, ptr::null()));
            if bridge::jni_clear_exception(env) || ctx.obj().is_null() {
                return;
            }
            let ctx_cls = LocalRef::adopt(env, get_class(env, ctx.obj()));
            if bridge::jni_clear_exception(env) || ctx_cls.obj().is_null() {
                return;
            }
            let get_cache = bridge::method_id(
                env,
                ctx_cls.obj(),
                c"getCacheDir",
                c"()Ljava/io/File;",
            );
            if get_cache.is_null() {
                return;
            }
            let dir_obj = LocalRef::adopt(env, call_obj(env, ctx.obj(), get_cache, ptr::null()));
            if bridge::jni_clear_exception(env) || dir_obj.obj().is_null() {
                return;
            }
            let dir_cls = LocalRef::adopt(env, get_class(env, dir_obj.obj()));
            if bridge::jni_clear_exception(env) || dir_cls.obj().is_null() {
                return;
            }
            let get_abs = bridge::method_id(
                env,
                dir_cls.obj(),
                c"getAbsolutePath",
                c"()Ljava/lang/String;",
            );
            if get_abs.is_null() {
                return;
            }
            let jpath = LocalRef::adopt(env, call_obj(env, dir_obj.obj(), get_abs, ptr::null()));
            if bridge::jni_clear_exception(env) || jpath.obj().is_null() {
                return;
            }
            bridge::from_jstring(env, jpath.obj())
        };
        if let Some(raw) = path
            && let Some(valid) = validate_cache_dir(&raw)
        {
            set_cache_dir(valid);
        }
    }

    fn current_shader_fingerprint() -> &'static str {
        static FINGERPRINT: OnceLock<String> = OnceLock::new();
        FINGERPRINT
            .get_or_init(|| {
                let mut h = blake3::Hasher::new();
                h.update(env!("CARGO_PKG_VERSION").as_bytes());
                h.update(&[0]);
                h.update(crate::render::android_shader_fingerprint().as_bytes());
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
            if self.armed {
                self.coordinator.abort_flush();
            }
        }
    }

    impl DeviceDiskCache {
        /// Opens or initializes the Vulkan `wgpu::PipelineCache` for `(adapter, device)`.
        ///
        /// Returns `None` on non-Vulkan backends (e.g. GLES) or when `Features::PIPELINE_CACHE`
        /// is not enabled on `device`.
        pub(crate) fn open(adapter: &wgpu::Adapter, device: &wgpu::Device) -> Option<Self> {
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
            });
            let loaded = cache_dir()
                .and_then(|dir| read_cache_file(&cache_file_path(&dir, &key), &key));
            let (initial_data, initial_hash) = match loaded {
                Some((bytes, hash)) => (Some(bytes), Some(hash)),
                None => (None, None),
            };
            #[allow(unsafe_code)]
            // SAFETY: `Features::PIPELINE_CACHE` is checked above. When `initial_data` is `Some`,
            // the bytes were loaded from this app's private Android `cacheDir`, passed bounded
            // regular-file size checks, matched `MAGIC`, matched the BLAKE3 adapter/driver/UUID/
            // shader key, and matched their BLAKE3 payload checksum. `fallback: true` instructs
            // wgpu to initialize an empty cache cleanly if the driver or wgpu header rejects it.
            let cache = unsafe {
                device.create_pipeline_cache(&wgpu::PipelineCacheDescriptor {
                    label: Some("rune-android-vk-pipeline-cache"),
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

        /// Returns the lightweight `(key, coordinator)` handle so callers can spawn the async
        /// save worker after releasing the device-cache mutex.
        pub(crate) fn save_handle(&self) -> ([u8; 32], Arc<SaveCoordinator>) {
            (self.key, Arc::clone(&self.coordinator))
        }

        /// Spawns a single background save worker when new pipelines were compiled and `cacheDir`
        /// is known. `snapshot` retrieves a fresh `wgpu::PipelineCache::get_data()` blob via a
        /// weak device-cache reference so no strong GPU handles are held across file I/O.
        pub(crate) fn flush_async(
            key: [u8; 32],
            coordinator: Arc<SaveCoordinator>,
            snapshot: impl Fn() -> Option<Vec<u8>> + Send + 'static,
        ) {
            if !has_cache_dir() {
                return;
            }
            let Some(first_gen) = coordinator.try_begin_flush() else {
                return;
            };
            let thread_coord = Arc::clone(&coordinator);
            let spawn = std::thread::Builder::new()
                .name("rune-vk-cache-save".into())
                .spawn(move || {
                    let coordinator = thread_coord;
                    let mut guard = FlushGuard {
                        coordinator: Arc::clone(&coordinator),
                        armed: true,
                    };
                    let mut current = Some(first_gen);
                    while let Some(gen_id) = current {
                        let Some(bytes) = snapshot() else {
                            // Advance flushed_gen so a live driver returning `None` from
                            // `get_data()` does not respawn a save thread on every present;
                            // evicted caches have no further dirty marks and exit immediately.
                            current = coordinator.finish_step(gen_id, None);
                            continue;
                        };
                        let mut persisted = None;
                        if !bytes.is_empty() && bytes.len() <= MAX_CACHE_BYTES {
                            let hash = *blake3::hash(&bytes).as_bytes();
                            if !coordinator.should_write(&hash) {
                                persisted = Some(hash);
                            } else if let Some(dir) = cache_dir()
                                && write_cache_file_atomic(&dir, &key, &bytes).is_ok()
                            {
                                persisted = Some(hash);
                            }
                        }
                        current = coordinator.finish_step(gen_id, persisted);
                    }
                    guard.armed = false;
                });
            if spawn.is_err() {
                coordinator.abort_flush();
            }
        }
    }
}

#[cfg(target_os = "android")]
pub(crate) use android_runtime::{DeviceDiskCache, capture_cache_dir_from_view};
