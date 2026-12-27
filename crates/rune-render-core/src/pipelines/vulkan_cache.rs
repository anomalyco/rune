//! Persistent wgpu Vulkan [`wgpu::PipelineCache`] storage for Android and Linux desktop.
//!
//! Vulkan drivers on Android (Mali, Adreno, llvmpipe/SwiftShader) and on Linux desktop
//! (Mesa RADV/ANV/NVK, llvmpipe, sandboxed environments without a shared driver cache, plus
//! `wgpu`'s own front-end setup) benefit from persisting `wgpu::PipelineCache::get_data()` across
//! launches and replaying it into `Device::create_pipeline_cache` with `fallback: true`.
//!
//! - **Android:** `<Context.getCacheDir()>/rune-pipeline-cache/vk-<16 hex>.bin` (private per-app
//!   directory; stale `vk-*.bin` files and foreign-PID `.tmp` files are pruned immediately).
//! - **Linux desktop:** `$RUNE_PIPELINE_CACHE_DIR` when set to an absolute path, otherwise
//!   `$XDG_CACHE_HOME/rune/pipeline-cache/vk-<16 hex>.bin`, falling back to
//!   `$HOME/.cache/rune/pipeline-cache/vk-<16 hex>.bin` when `XDG_CACHE_HOME` is unset, empty,
//!   relative, or invalid (shared across Rune apps and hybrid GPUs; keeps up to
//!   [`LINUX_MAX_CACHE_FILES`] most-recently-modified `vk-*.bin` files and only removes
//!   foreign-PID `.tmp` files older than [`TMP_ORPHAN_AGE`]).
//! - **Prebuilt / appliance caches:** Set `RUNE_PIPELINE_CACHE_DIR` (absolute directory path) and
//!   optionally `RUNE_PIPELINE_CACHE_APP_ID` (stable non-empty identifier replacing the
//!   canonicalized executable-path hash) to seed and replay caches across relocated binaries.
//!   Entries remain keyed on adapter/driver IDs, `pipeline_cache_uuid`, pointer width, crate
//!   version, and shader fingerprints; on Mesa drivers (including Raspberry Pi 4 / CM4 `V3D 4.x`,
//!   where cold builds should also set `V3D_DEBUG=opt_compile_time`), pair with Mesa's own shader
//!   cache directory (`MESA_SHADER_CACHE_DIR`).
//!
//! # Memory trade-off & Linux NVIDIA default
//!
//! On Linux with NVIDIA's proprietary Vulkan driver (`vendor == 0x10DE`, non-NVK/Mesa), the
//! driver already maintains a persistent on-disk shader cache (`~/.cache/nvidia/GLCache`).
//! Replaying a `vk-*.bin` blob into `vkCreatePipelineCache` makes the driver spin up its
//! in-process compiler on every warm launch, permanently pinning a `~12.4 MiB` anonymous mapping
//! for the process lifetime with no startup-time benefit over the driver's own cache. Rune
//! therefore skips opening `wgpu::PipelineCache` by default on Linux proprietary NVIDIA unless
//! NVIDIA's own disk cache was disabled (`__GL_SHADER_DISK_CACHE=0`) or the user explicitly sets
//! `RUNE_PIPELINE_CACHE=on`.
//!
//! On all other Vulkan adapters (Android, Linux Mesa RADV/ANV/NVK/llvmpipe, or when forced on),
//! Rune drops the `wgpu::PipelineCache` handle after flushing to disk during idle rest
//! (`give_back()`) or park (`clear_for_park()`) — keeping it live across active `trim_unused()`
//! frames — and reopens it lazily from `vk-*.bin` if another pipeline compiles later. Active
//! internal compiles hold a `PipelineCacheGuard` borrow and external `Gpu::pipeline_cache()` /
//! `Frame::pipeline_cache()` clones pin the handle open so in-flight or companion builds never
//! detach from persistence. Apps can also opt out process-wide via `set_pipeline_cache`
//! or `set_pipeline_cache`; `RUNE_PIPELINE_CACHE=on|off` overrides the API setting.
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

use std::fmt::{self, Write as _};
use std::path::{Path, PathBuf};
use std::time::Duration;

pub mod coordinator;
#[cfg(any(target_os = "android", target_os = "linux", target_os = "macos", target_os = "windows"))]
pub mod fingerprint;
#[cfg(any(target_os = "android", target_os = "linux", target_os = "macos", target_os = "windows"))]
pub mod runtime;
pub mod storage;

pub use coordinator::SaveCoordinator;
#[cfg(any(target_os = "android", target_os = "linux", target_os = "macos", target_os = "windows", any(test, feature = "test-hooks")))]
pub use coordinator::{
    BeginSpawn, CacheHandleEffect, CacheHandleEvent, CacheHandleState, FinishSpawnAction,
    FinishStep, ReleaseDecision, step_cache_handle,
};
#[cfg(any(target_os = "android", target_os = "linux", target_os = "macos", target_os = "windows"))]
pub use runtime::{
    AcquireMode, DeviceDiskCache, DiskReleaseAction, InstallReopenedResult, SaveCoordinators,
    VulkanDiskCaches,
};
#[cfg(any(target_os = "android", target_os = "linux", target_os = "macos", target_os = "windows", any(test, feature = "test-hooks")))]
pub use storage::{
    PrunePolicy, SyncOutcome, read_cache_file, sync_cache_payload, sync_cache_payload_with_prefix,
};
#[cfg(any(test, feature = "test-hooks"))]
pub use storage::{
    CacheRejectReason, decode_cache, encode_cache, is_expired_orphan_tmp,
    write_cache_file_atomic_in_dir, write_cache_file_atomic_in_dir_with_prefix,
};

/// PCI vendor ID for NVIDIA GPUs.
pub const NVIDIA_VENDOR_ID: u32 = 0x10DE;

/// Returns `true` for Broadcom VideoCore VI (`V3D 4.x`, e.g. Raspberry Pi 4 / CM4) Vulkan
/// adapters whose Mesa V3DV shader compiler takes minutes per cold Windfoil or pinned variant.
#[inline]
#[must_use]
pub fn is_slow_embedded_vulkan_adapter(backend: rune_gpu::Backend, name: &str) -> bool {
    backend == rune_gpu::Backend::Vulkan && name.starts_with("V3D 4.")
}

/// Subdirectory created under the Android app's `cacheDir`.
#[cfg(any(target_os = "android", any(test, feature = "test-hooks")))]
pub const ANDROID_CACHE_SUBDIR: &str = "rune-pipeline-cache";

/// App directory segment under `$XDG_CACHE_HOME` (or `$HOME/.cache`) on Linux desktop.
#[cfg(any(target_os = "linux", any(test, feature = "test-hooks")))]
pub const LINUX_CACHE_APP_DIR: &str = "rune";

/// Subdirectory under `$XDG_CACHE_HOME/rune` on Linux desktop.
#[cfg(any(target_os = "linux", any(test, feature = "test-hooks")))]
pub const LINUX_CACHE_SUBDIR: &str = "pipeline-cache";

/// Maximum `vk-*.bin` cache files retained in Linux's shared cache directory so multiple Rune
/// apps or hybrid iGPU/dGPU adapters coexist without evicting each other.
#[cfg(any(target_os = "linux", any(test, feature = "test-hooks")))]
pub const LINUX_MAX_CACHE_FILES: usize = 8;

/// App directory segment under `~/Library/Caches` on macOS.
#[cfg(any(target_os = "macos", any(test, feature = "test-hooks")))]
pub const MACOS_CACHE_APP_DIR: &str = "rune";

/// Subdirectory under `~/Library/Caches/rune` on macOS.
#[cfg(any(target_os = "macos", any(test, feature = "test-hooks")))]
pub const MACOS_CACHE_SUBDIR: &str = "pipeline-cache";

/// Maximum `mtl-*.bin` cache files retained in macOS's shared cache directory.
#[cfg(any(target_os = "macos", any(test, feature = "test-hooks")))]
pub const MACOS_MAX_CACHE_FILES: usize = 8;

/// App directory segment under `%LOCALAPPDATA%` on Windows.
#[cfg(any(target_os = "windows", any(test, feature = "test-hooks")))]
pub const WINDOWS_CACHE_APP_DIR: &str = "rune";

/// Subdirectory under `%LOCALAPPDATA%\rune` on Windows.
#[cfg(any(target_os = "windows", any(test, feature = "test-hooks")))]
pub const WINDOWS_CACHE_SUBDIR: &str = "pipeline-cache";

/// Maximum `dx-*.bin` / `dxu-*.bin` cache files retained per tier in Windows's shared cache directory.
#[cfg(any(target_os = "windows", any(test, feature = "test-hooks")))]
pub const WINDOWS_MAX_CACHE_FILES: usize = 8;

/// Filename prefix for persisted Vulkan auxiliary pipeline cache files (`vk-<16 hex>.bin`).
pub const VULKAN_FILE_PREFIX: &str = "vk-";

/// Filename prefix for persisted Vulkan uber/fill pipeline cache files (`vku-<16 hex>.bin`).
///
/// Prefix-disjoint from [`VULKAN_FILE_PREFIX`] (`"vk-"`) so `PrunePolicy::Private`'s
/// `starts_with(prefix)` cleanup on one tier never deletes files belonging to the other tier.
pub const VULKAN_UBER_FILE_PREFIX: &str = "vku-";

/// Logical Vulkan pipeline cache tier: startup-critical uber + atlas-fill pipelines (`vku-*.bin`)
/// versus auxiliary secondary/pinned/effect pipelines (`vk-*.bin`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum VulkanCacheTier {
    Uber,
    Auxiliary,
}

impl VulkanCacheTier {
    /// On-disk filename prefix for this tier (`"vku-"` vs `"vk-"`).
    #[inline]
    pub const fn file_prefix(self) -> &'static str {
        match self {
            Self::Uber => VULKAN_UBER_FILE_PREFIX,
            Self::Auxiliary => VULKAN_FILE_PREFIX,
        }
    }

    /// Diagnostic label passed to `wgpu::PipelineCacheDescriptor`.
    #[inline]
    pub const fn cache_label(self) -> &'static str {
        if cfg!(target_os = "macos") {
            "rune-mtl-pipeline-cache"
        } else if cfg!(target_os = "windows") {
            match self {
                Self::Uber => "rune-dxu-pipeline-cache",
                Self::Auxiliary => "rune-dx-pipeline-cache",
            }
        } else {
            match self {
                Self::Uber => "rune-vku-pipeline-cache",
                Self::Auxiliary => "rune-vk-pipeline-cache",
            }
        }
    }

    /// Background save thread name for this tier.
    #[inline]
    pub const fn save_thread_name(self) -> &'static str {
        if cfg!(target_os = "macos") {
            "rune-mtl-cache-save"
        } else if cfg!(target_os = "windows") {
            match self {
                Self::Uber => "rune-dxu-cache-save",
                Self::Auxiliary => "rune-dx-cache-save",
            }
        } else {
            match self {
                Self::Uber => "rune-vku-cache-save",
                Self::Auxiliary => "rune-vk-cache-save",
            }
        }
    }
}

/// Filename prefix for persisted macOS Metal binary archive cache files (`mtl-<16 hex>.bin`).
pub const METAL_FILE_PREFIX: &str = "mtl-";

/// Filename prefix for persisted Windows DX12 auxiliary pipeline cache files (`dx-<16 hex>.bin`).
pub const DX12_FILE_PREFIX: &str = "dx-";

/// Filename prefix for persisted Windows DX12 uber pipeline cache files (`dxu-<16 hex>.bin`).
///
/// Prefix-disjoint from [`DX12_FILE_PREFIX`] (`"dx-"`) so per-tier pruning never collides.
pub const DX12_UBER_FILE_PREFIX: &str = "dxu-";

/// Minimum age before a foreign-PID `vk-*.tmp` file in a shared cache directory is considered
/// orphaned and pruned (avoids racing a concurrent Rune process mid-write).
pub const TMP_ORPHAN_AGE: Duration = Duration::from_secs(300);

/// Versioned envelope magic (`Rune Vulkan Pipeline Cache v1`).
pub const MAGIC: [u8; 8] = *b"RUNEVPC1";

/// Fixed envelope header size in bytes: magic (8) + key (32) + len (8) + payload BLAKE3 (32).
pub const HEADER_LEN: usize = 8 + 32 + 8 + 32;

/// Hard upper bound on a single serialized pipeline cache payload (16 MiB).
///
/// Rune's built-in uber, fill, and pass pipelines typically serialize to a few hundred KiB;
/// capping reads and writes at 16 MiB prevents a corrupt or runaway cache file from causing
/// unbounded startup memory allocation.
pub const MAX_CACHE_BYTES: usize = 16 * 1024 * 1024;

/// Adapter, driver, ABI, and shader identity fields hashed into a 32-byte cache key.
#[derive(Clone, Copy, Debug)]
pub struct CacheKeyInput<'a> {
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

fn hash_str_field(hasher: &mut rune_core::blake3::Hasher, value: &str) {
    hasher.update(&(value.len() as u64).to_le_bytes());
    hasher.update(value.as_bytes());
}

/// Computes the deterministic 32-byte BLAKE3 identity key for a Vulkan adapter and shader build.
///
/// Variable-length string fields are length-prefixed so adjacent fields cannot collide across
/// boundaries.
pub fn compute_cache_key(input: &CacheKeyInput<'_>) -> [u8; 32] {
    let mut hasher = rune_core::blake3::Hasher::new();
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

/// Zero-allocation `Display` adapter writing the 16-char lowercase hex prefix of a 32-byte key.
pub(super) struct KeyHexPrefix<'a>(pub(super) &'a [u8; 32]);

impl fmt::Display for KeyHexPrefix<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        const HEX: &[u8; 16] = b"0123456789abcdef";
        let mut buf = [0u8; 16];
        for (i, &byte) in self.0[..8].iter().enumerate() {
            buf[i * 2] = HEX[(byte >> 4) as usize];
            buf[i * 2 + 1] = HEX[(byte & 0x0f) as usize];
        }
        // Every byte comes from `HEX` (pure ASCII), so UTF-8 conversion is infallible.
        f.write_str(std::str::from_utf8(&buf).unwrap_or(""))
    }
}

pub fn key_hex_prefix(key: &[u8; 32]) -> String {
    let mut out = String::with_capacity(16);
    write!(out, "{}", KeyHexPrefix(key)).ok();
    out
}

/// Deterministic ASCII filename for `key` with `prefix` (`<prefix><16 hex chars>.bin`).
pub fn cache_filename_with_prefix(prefix: &str, key: &[u8; 32]) -> String {
    let mut out = String::with_capacity(prefix.len() + 16 + 4);
    write!(out, "{prefix}{}.bin", KeyHexPrefix(key)).ok();
    out
}

/// Deterministic ASCII filename for `key` (`vk-<16 hex chars>.bin`).
pub fn cache_filename(key: &[u8; 32]) -> String {
    cache_filename_with_prefix(VULKAN_FILE_PREFIX, key)
}

/// Deterministic ASCII filename for a macOS Metal binary archive (`mtl-<16 hex chars>.bin`).
#[cfg(any(target_os = "macos", any(test, feature = "test-hooks")))]
pub fn metal_cache_filename(key: &[u8; 32]) -> String {
    cache_filename_with_prefix(METAL_FILE_PREFIX, key)
}

/// Full cache file path directly inside `cache_dir` using `prefix`.
pub fn cache_file_path_in_dir_with_prefix(cache_dir: &Path, prefix: &str, key: &[u8; 32]) -> PathBuf {
    cache_dir.join(cache_filename_with_prefix(prefix, key))
}

/// Full cache file path directly inside `cache_dir`.
pub fn cache_file_path_in_dir(cache_dir: &Path, key: &[u8; 32]) -> PathBuf {
    cache_file_path_in_dir_with_prefix(cache_dir, VULKAN_FILE_PREFIX, key)
}

/// Full macOS Metal binary archive path directly inside `cache_dir` (`mtl-<16 hex>.bin`).
#[cfg(any(target_os = "macos", any(test, feature = "test-hooks")))]
pub fn metal_cache_file_path_in_dir(cache_dir: &Path, key: &[u8; 32]) -> PathBuf {
    cache_file_path_in_dir_with_prefix(cache_dir, METAL_FILE_PREFIX, key)
}

/// Validates an environment- or JNI-supplied directory path string before using it.
///
/// Rejects empty strings, embedded NUL bytes, and relative paths (matching the XDG Base
/// Directory Specification requirement that directory env vars be absolute).
pub fn validate_cache_dir(raw: &str) -> Option<PathBuf> {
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
#[cfg(any(target_os = "linux", any(test, feature = "test-hooks")))]
pub fn resolve_linux_cache_dir(
    xdg_cache_home: Option<&str>,
    home: Option<&str>,
) -> Option<PathBuf> {
    // Push onto the validated owned `PathBuf` in place: each `join` would copy the whole path.
    if let Some(mut xdg) = xdg_cache_home.and_then(validate_cache_dir) {
        xdg.extend([LINUX_CACHE_APP_DIR, LINUX_CACHE_SUBDIR]);
        return Some(xdg);
    }
    home.and_then(validate_cache_dir).map(|mut h| {
        h.extend([".cache", LINUX_CACHE_APP_DIR, LINUX_CACHE_SUBDIR]);
        h
    })
}

/// Resolves the macOS Metal pipeline cache directory (`$HOME/Library/Caches/rune/pipeline-cache`)
/// when `HOME` is non-empty, absolute, and free of embedded NUL bytes; otherwise `None`.
#[cfg(any(target_os = "macos", any(test, feature = "test-hooks")))]
pub fn resolve_macos_cache_dir(home: Option<&str>) -> Option<PathBuf> {
    home.and_then(validate_cache_dir).map(|mut h| {
        h.extend(["Library", "Caches", MACOS_CACHE_APP_DIR, MACOS_CACHE_SUBDIR]);
        h
    })
}

/// Resolves the Windows DX12 pipeline cache directory (`%LOCALAPPDATA%\rune\pipeline-cache`)
/// when `LOCALAPPDATA` is non-empty, absolute, and free of embedded NUL bytes; otherwise `None`.
#[cfg(any(target_os = "windows", any(test, feature = "test-hooks")))]
pub fn resolve_windows_cache_dir(local_app_data: Option<&str>) -> Option<PathBuf> {
    local_app_data.and_then(validate_cache_dir).map(|mut dir| {
        dir.extend([WINDOWS_CACHE_APP_DIR, WINDOWS_CACHE_SUBDIR]);
        dir
    })
}

/// Three-state override parsed from `RUNE_PIPELINE_CACHE`.
///
/// - `"1" | "true" | "on" | "yes"` (case-insensitive): [`Self::ForceOn`] — forces Rune's
///   persistent Vulkan `wgpu::PipelineCache` on even on Linux proprietary NVIDIA or when an app
///   opted out via `App::pipeline_cache(false)` / `set_pipeline_cache(false)`.
/// - `"0" | "false" | "off" | "no"` (case-insensitive): [`Self::ForceOff`] — disables Rune's
///   persistent Vulkan `wgpu::PipelineCache` everywhere.
/// - Unset, empty, or any other value: [`Self::Default`] — follows the app's API setting and
///   skips redundant Linux proprietary NVIDIA caching (saving `~12.4 MiB` of resident driver
///   compiler memory on warm starts while keeping identical startup speed via NVIDIA's own shader
///   disk cache).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EnvOverride {
    Default,
    ForceOn,
    ForceOff,
}

/// Parses `RUNE_PIPELINE_CACHE` into a three-state [`EnvOverride`].
pub fn parse_env_override(value: Option<&str>) -> EnvOverride {
    let Some(raw) = value else { return EnvOverride::Default };
    let trimmed = raw.trim();
    if trimmed == "1"
        || trimmed.eq_ignore_ascii_case("true")
        || trimmed.eq_ignore_ascii_case("on")
        || trimmed.eq_ignore_ascii_case("yes")
    {
        EnvOverride::ForceOn
    } else if trimmed == "0"
        || trimmed.eq_ignore_ascii_case("false")
        || trimmed.eq_ignore_ascii_case("off")
        || trimmed.eq_ignore_ascii_case("no")
    {
        EnvOverride::ForceOff
    } else {
        EnvOverride::Default
    }
}

/// Returns `false` only when `RUNE_PIPELINE_CACHE` explicitly disables caching (`"0"`, `"false"`,
/// `"off"`, or `"no"`).
pub fn env_allows_cache(value: Option<&str>) -> bool {
    !matches!(parse_env_override(value), EnvOverride::ForceOff)
}

/// Returns `true` when NVIDIA's own shader disk cache was explicitly disabled via
/// `__GL_SHADER_DISK_CACHE=0` (or `"false"`).
pub fn nvidia_disk_cache_disabled(value: Option<&str>) -> bool {
    value.is_some_and(|raw| {
        let trimmed = raw.trim();
        trimmed == "0" || trimmed.eq_ignore_ascii_case("false")
    })
}

#[inline]
fn contains_ascii_ignore_case(haystack: &str, needle: &[u8]) -> bool {
    haystack
        .as_bytes()
        .windows(needle.len())
        .any(|window| window.eq_ignore_ascii_case(needle))
}

/// Returns `true` for NVIDIA's proprietary Vulkan driver (`0x10DE`, excluding Mesa/NVK).
pub fn is_proprietary_nvidia(vendor: u32, driver: &str, driver_info: &str) -> bool {
    if vendor != NVIDIA_VENDOR_ID {
        return false;
    }
    !contains_ascii_ignore_case(driver, b"nvk")
        && !contains_ascii_ignore_case(driver, b"mesa")
        && !contains_ascii_ignore_case(driver_info, b"nvk")
        && !contains_ascii_ignore_case(driver_info, b"mesa")
}

/// Decides whether `DeviceDiskCache::open` should create a persistent Vulkan `wgpu::PipelineCache`.
pub fn should_open_disk_cache(
    env_override: EnvOverride,
    api_enabled: bool,
    is_linux_desktop: bool,
    vendor: u32,
    driver: &str,
    driver_info: &str,
    nvidia_gl_cache_env: Option<&str>,
) -> bool {
    match env_override {
        EnvOverride::ForceOff => false,
        EnvOverride::ForceOn => true,
        EnvOverride::Default => {
            if !api_enabled {
                return false;
            }
            if is_linux_desktop
                && is_proprietary_nvidia(vendor, driver, driver_info)
                && !nvidia_disk_cache_disabled(nvidia_gl_cache_env)
            {
                return false;
            }
            true
        }
    }
}

/// Hashes an executable path's raw OS bytes into a fixed-length hex app identity for shared
/// cache directories (Linux and macOS) so distinct Rune apps do not overwrite each other's cache
/// files.
#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows", any(test, feature = "test-hooks")))]
pub fn app_identity_from_exe_path(path: &Path) -> Option<String> {
    let bytes = path.as_os_str().as_encoded_bytes();
    (!bytes.is_empty()).then(|| rune_core::blake3::hash(bytes).to_hex().as_str().to_owned())
}

pub use super::{choose_pipeline_cache, pipeline_cache_enabled};

#[cfg(target_os = "android")]
static ANDROID_CACHE_DIR: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

#[cfg(target_os = "android")]
pub fn set_android_vulkan_cache_dir(path: PathBuf) {
    if !path.is_absolute() {
        return;
    }
    ANDROID_CACHE_DIR.set(path).ok();
}

#[cfg(target_os = "android")]
pub fn android_vulkan_cache_dir() -> Option<PathBuf> {
    ANDROID_CACHE_DIR.get().cloned()
}

#[cfg(test)]
#[path = "vulkan_cache/split_tests.rs"]
mod split_tests;
