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

/// Hashes an explicit `RUNE_PIPELINE_CACHE_APP_ID` override when non-empty and free of NUL bytes,
/// decoupling the cache key from the executable's filesystem path for prebuilt appliance images.
#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows", test))]
pub(super) fn resolve_app_identity_override(raw: Option<&str>) -> Option<Box<str>> {
    let id = raw.filter(|s| !s.is_empty() && !s.contains('\0'))?;
    Some(Box::from(rune_core::blake3::hash(id.as_bytes()).to_hex().as_str()))
}

#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
fn env_cache_dir_override() -> Option<PathBuf> {
    rune_core::env::var("RUNE_PIPELINE_CACHE_DIR")
        .as_deref()
        .and_then(super::validate_cache_dir)
}

#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
pub(super) fn current_app_identity() -> Option<&'static str> {
    static APP_ID: OnceLock<Option<Box<str>>> = OnceLock::new();
    APP_ID
        .get_or_init(|| {
            if let Some(id) = resolve_app_identity_override(
                rune_core::env::var("RUNE_PIPELINE_CACHE_APP_ID").as_deref(),
            ) {
                return Some(id);
            }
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
            if let Some(dir) = env_cache_dir_override() {
                return Some(dir);
            }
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
            if let Some(dir) = env_cache_dir_override() {
                return Some(dir);
            }
            let home = rune_core::env::var("HOME");
            super::resolve_macos_cache_dir(home.as_deref())
        })
        .clone()
}

#[cfg(target_os = "windows")]
pub fn platform_cache_dir() -> Option<PathBuf> {
    static CACHE_DIR: OnceLock<Option<PathBuf>> = OnceLock::new();
    CACHE_DIR
        .get_or_init(|| {
            if let Some(dir) = env_cache_dir_override() {
                return Some(dir);
            }
            let local_app_data = rune_core::env::var("LOCALAPPDATA");
            super::resolve_windows_cache_dir(local_app_data.as_deref())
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

#[cfg(target_os = "windows")]
pub(super) const fn platform_prune_policy() -> PrunePolicy {
    PrunePolicy::Shared { max_bins: super::WINDOWS_MAX_CACHE_FILES }
}

#[cfg(any(target_os = "android", target_os = "linux", target_os = "windows"))]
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
    #[cfg(any(target_os = "android", target_os = "linux", target_os = "windows"))]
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
                let mut feed = |part: &str| {
                    h.update(&(part.len() as u64).to_le_bytes());
                    h.update(part.as_bytes());
                };
                for part in [
                    uber_wgsl::windfoil_blake3(),
                    uber_wgsl::classic_blake3(),
                    uber_wgsl::GLYPH_COMPACT,
                    uber_wgsl::GLYPH_COMPACT_UNFADED,
                    uber_wgsl::GLYPH_COMPACT_LCD,
                    uber_wgsl::GLYPH_COMPACT_LCD_UNFADED,
                    uber_wgsl::GLYPH_LCD_ATLAS,
                ] {
                    feed(part);
                }
                crate::ensure_fx_bootstrap();
                if let Some(hooks) = crate::layers_core::fx_make_hooks() {
                    for &part in (hooks.fx_shader_sources)() {
                        feed(part);
                    }
                }
                feed(uber_wgsl::SURFACE_ALPHA);
                Box::from(h.finalize().to_hex().as_str())
            })
            .as_ref()
    }
}

#[cfg(any(target_os = "android", target_os = "linux"))]
pub(super) fn backend_device_props(adapter: &rune_gpu::Adapter) -> (u32, u32, [u8; 16]) {
    adapter.pipeline_cache_props()
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
pub(super) fn backend_device_props(_adapter: &rune_gpu::Adapter) -> (u32, u32, [u8; 16]) {
    // Native Metal (`RUNEMPC1`) and DX12 (`RUNEDXC1`) cache headers additionally key payloads on
    // GPU and OS/driver identity (`vendor_id`, `device_id`, `sub_sys_id`, `revision`, driver
    // version, and adapter description on DX12).
    (0, 0, [0u8; 16])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_v3d_4_slow_embedded_vulkan_adapter() {
        assert!(super::super::is_slow_embedded_vulkan_adapter(
            rune_gpu::Backend::Vulkan,
            "V3D 4.2.14.0",
        ));
        assert!(!super::super::is_slow_embedded_vulkan_adapter(
            rune_gpu::Backend::Vulkan,
            "V3D 7.1.7.0",
        ));
        assert!(!super::super::is_slow_embedded_vulkan_adapter(
            rune_gpu::Backend::Noop,
            "V3D 4.2.14.0",
        ));
    }

    #[test]
    fn app_identity_override_rejects_empty_and_nul() {
        assert_eq!(resolve_app_identity_override(None), None);
        assert_eq!(resolve_app_identity_override(Some("")), None);
        assert_eq!(resolve_app_identity_override(Some("bad\0id")), None);
        let a = resolve_app_identity_override(Some("kiosk-app"));
        let b = resolve_app_identity_override(Some("kiosk-app"));
        let c = resolve_app_identity_override(Some("other-app"));
        assert!(a.is_some());
        assert_eq!(a, b);
        assert_ne!(a, c);
    }
}
