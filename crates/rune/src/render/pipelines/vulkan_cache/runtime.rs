//! Live Vulkan [`wgpu::PipelineCache`] integration for Android and Linux desktop.

use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

use super::{
    CacheKeyInput, DiskCacheSlot, FlushPlan, PrunePolicy, SaveCoordinator, cache_file_path_in_dir,
    compute_cache_key, env_allows_cache, read_cache_file, spawn_flush_worker,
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

#[allow(unsafe_code)]
fn create_wgpu_pipeline_cache(
    device: &wgpu::Device,
    key: &[u8; 32],
) -> (wgpu::PipelineCache, Option<[u8; 32]>) {
    let loaded = platform_cache_dir()
        .and_then(|dir| read_cache_file(&cache_file_path_in_dir(&dir, key), key));
    let (initial_data, initial_hash) = match loaded {
        Some((bytes, hash)) => (Some(bytes), Some(hash)),
        None => (None, None),
    };
    // SAFETY: callers verify `Features::PIPELINE_CACHE` before opening a `DeviceDiskCache`. When
    // `initial_data` is `Some`, the bytes were loaded from the user's/app's cache directory
    // without following symlinks, passed bounded regular-file size checks, matched `MAGIC`,
    // matched the BLAKE3 adapter/driver/UUID/shader key, and matched their BLAKE3 payload
    // checksum. `fallback: true` instructs wgpu to initialize an empty cache cleanly if the
    // driver or wgpu header rejects it.
    let cache = unsafe {
        device.create_pipeline_cache(&wgpu::PipelineCacheDescriptor {
            label: Some("rune-vk-pipeline-cache"),
            data: initial_data.as_deref(),
            fallback: true,
        })
    };
    (cache, initial_hash)
}

/// Per-device Vulkan `wgpu::PipelineCache` paired with its persistence key and async save
/// coordinator. Held inside `DevicePipelineCache`'s store so device drop, device loss, or
/// post-flush/idle release drops the `wgpu::PipelineCache` handle before `wgpu::Device` drops,
/// allowing the driver to reclaim its backing memory while reopening lazily from disk if a later
/// pipeline compiles.
pub(crate) struct DeviceDiskCache {
    slot: DiskCacheSlot<wgpu::PipelineCache>,
}

impl DeviceDiskCache {
    /// Opens or initializes the Vulkan `wgpu::PipelineCache` for `(adapter, device)`.
    /// Returns `None` on non-Vulkan backends or when `Features::PIPELINE_CACHE` is absent.
    pub(crate) fn open(adapter: &wgpu::Adapter, device: &wgpu::Device) -> Option<Self> {
        if !disk_cache_enabled() { return None; }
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
        let (cache, initial_hash) = create_wgpu_pipeline_cache(device, &key);
        Some(Self { slot: DiskCacheSlot::new(cache, key, initial_hash) })
    }

    /// Lazily recreates a `wgpu::PipelineCache` handle from disk outside any cache lock after a
    /// previous idle/post-flush release.
    pub(crate) fn reopen_handle(
        device: &wgpu::Device,
        key: &[u8; 32],
    ) -> Option<(wgpu::PipelineCache, Option<[u8; 32]>)> {
        if !disk_cache_enabled() || !device.features().contains(wgpu::Features::PIPELINE_CACHE) {
            return None;
        }
        Some(create_wgpu_pipeline_cache(device, key))
    }

    pub(crate) fn key(&self) -> [u8; 32] { self.slot.key() }

    pub(crate) fn is_live(&self) -> bool { self.slot.is_live() }

    pub(crate) fn mark_dirty(&self) { self.slot.mark_dirty(); }

    pub(crate) fn coordinator(&self) -> Arc<SaveCoordinator> { self.slot.coordinator() }

    pub(crate) fn try_borrow_for_lease(&self) -> Option<(wgpu::PipelineCache, Arc<SaveCoordinator>)> {
        self.slot.try_borrow_for_lease()
    }

    pub(crate) fn try_borrow_detached(&self) -> Option<wgpu::PipelineCache> {
        self.slot.try_borrow_detached()
    }

    pub(crate) fn install_reopened(
        &mut self,
        fresh: wgpu::PipelineCache,
        loaded_hash: Option<[u8; 32]>,
        lease: bool,
    ) -> (wgpu::PipelineCache, Option<wgpu::PipelineCache>, Arc<SaveCoordinator>) {
        self.slot.install_reopened(fresh, loaded_hash, lease)
    }

    pub(crate) fn take_if_idle(&mut self) -> Option<wgpu::PipelineCache> {
        self.slot.take_if_idle()
    }

    pub(crate) fn request_flush_or_release(
        &mut self,
        release: bool,
    ) -> FlushPlan<wgpu::PipelineCache> {
        self.slot.request_flush_or_release(release)
    }

    /// Spawns a single background save worker when new pipelines were compiled and a valid cache
    /// directory is resolved, invoking `on_idle` once pending generations drain so the live
    /// `wgpu::PipelineCache` handle can be released off the UI thread.
    pub(crate) fn flush_async(
        key: [u8; 32],
        coordinator: Arc<SaveCoordinator>,
        snapshot: impl Fn() -> Option<Vec<u8>> + Send + 'static,
        on_idle: impl Fn() + Send + 'static,
    ) {
        let dir = disk_cache_enabled().then(platform_cache_dir).flatten();
        spawn_flush_worker(dir, key, platform_prune_policy(), coordinator, snapshot, on_idle);
    }
}