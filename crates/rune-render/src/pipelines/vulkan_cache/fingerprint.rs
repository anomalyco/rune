//! Environment resolution, cache directory discovery, prune policy, adapter properties, and
//! per-tier build-time shader fingerprints for persistent Vulkan / Metal pipeline caches.

use std::path::PathBuf;
use std::sync::OnceLock;

use super::{EnvOverride, PrunePolicy, VulkanCacheTier, parse_env_override};

pub(super) fn pipeline_cache_env_override() -> EnvOverride {
    static OVERRIDE: OnceLock<EnvOverride> = OnceLock::new();
    *OVERRIDE.get_or_init(|| parse_env_override(rune_core::env::var("RUNE_PIPELINE_CACHE").as_deref()))
}

#[cfg(target_os = "linux")]
pub(super) fn nvidia_gl_cache_env() -> Option<&'static str> {
    static VALUE: OnceLock<Option<Box<str>>> = OnceLock::new();
    VALUE
        .get_or_init(|| rune_core::env::var("__GL_SHADER_DISK_CACHE").map(String::into_boxed_str))
        .as_deref()
}

#[cfg(not(target_os = "linux"))]
pub(super) fn nvidia_gl_cache_env() -> Option<&'static str> {
    None
}

#[cfg(target_os = "android")]
pub(super) fn current_app_identity() -> Option<&'static str> {
    None
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(super) fn current_app_identity() -> Option<&'static str> {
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
pub(super) const fn platform_prune_policy() -> PrunePolicy {
    PrunePolicy::Private
}

#[cfg(target_os = "linux")]
pub(super) const fn platform_prune_policy() -> PrunePolicy {
    PrunePolicy::Shared { max_bins: super::LINUX_MAX_CACHE_FILES }
}

#[cfg(target_os = "macos")]
pub(super) const fn platform_prune_policy() -> PrunePolicy {
    PrunePolicy::Shared { max_bins: super::MACOS_MAX_CACHE_FILES }
}

#[cfg(any(target_os = "android", target_os = "linux"))]
fn hash_versioned_fingerprint(digest: &str) -> Box<str> {
    let mut h = rune_core::blake3::Hasher::new();
    h.update(env!("CARGO_PKG_VERSION").as_bytes());
    h.update(&[0]);
    h.update(digest.as_bytes());
    Box::from(h.finalize().to_hex().as_str())
}

/// Build-time shader fingerprint for `tier`, versioned with `CARGO_PKG_VERSION`.
///
/// On Android and Linux Vulkan, `VulkanCacheTier::Uber` hashes only Classic + Windfoil uber
/// digests (`vku-*.bin`) while `VulkanCacheTier::Auxiliary` hashes the remaining 14 non-uber
/// built-in shaders (`vk-*.bin`). On macOS, a single Metal archive covers all shaders.
pub(super) fn current_shader_fingerprint_for_tier(tier: VulkanCacheTier) -> &'static str {
    #[cfg(any(target_os = "android", target_os = "linux"))]
    {
        match tier {
            VulkanCacheTier::Uber => {
                static UBER_FP: OnceLock<Box<str>> = OnceLock::new();
                UBER_FP
                    .get_or_init(|| hash_versioned_fingerprint(&crate::vulkan_uber_shader_fingerprint()))
                    .as_ref()
            }
            VulkanCacheTier::Auxiliary => {
                static AUX_FP: OnceLock<Box<str>> = OnceLock::new();
                AUX_FP
                    .get_or_init(|| hash_versioned_fingerprint(&crate::vulkan_shader_fingerprint()))
                    .as_ref()
            }
        }
    }
    #[cfg(target_os = "macos")]
    {
        let _ = tier;
        static FINGERPRINT: OnceLock<Box<str>> = OnceLock::new();
        FINGERPRINT
            .get_or_init(|| {
                let mut h = rune_core::blake3::Hasher::new();
                h.update(env!("CARGO_PKG_VERSION").as_bytes());
                h.update(&[0]);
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
                Box::from(h.finalize().to_hex().as_str())
            })
            .as_ref()
    }
}

#[cfg(any(target_os = "android", target_os = "linux"))]
#[allow(unsafe_code)]
pub(super) fn backend_device_props(adapter: &rune_gpu::Adapter) -> (u32, u32, [u8; 16]) {
    // SAFETY: borrows the Vulkan HAL adapter only to copy its immutable
    // `VkPhysicalDeviceProperties` value (API version, driver version, pipeline cache UUID).
    if let Some(hal) = unsafe { adapter.as_hal::<rune_gpu::hal::api::Vulkan>() } {
        let p = hal.physical_device_capabilities().properties();
        return (p.api_version, p.driver_version, p.pipeline_cache_uuid);
    }
    (0, 0, [0u8; 16])
}

#[cfg(target_os = "macos")]
pub(super) fn backend_device_props(_adapter: &rune_gpu::Adapter) -> (u32, u32, [u8; 16]) {
    // Rune's native Metal cache header (`RUNEMPC1`) additionally keys the `MTLBinaryArchive`
    // payload on `MTLDevice::name` and `NSProcessInfo::operatingSystemVersionString`.
    (0, 0, [0u8; 16])
}
