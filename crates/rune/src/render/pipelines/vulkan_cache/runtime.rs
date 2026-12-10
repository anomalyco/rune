//! Live Vulkan `wgpu::PipelineCache` handle management and background save thread for Android and
//! Linux desktop.

use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

use super::{
    BeginSpawn, CacheHandleEffect, CacheHandleEvent, CacheHandleState, CacheKeyInput, EnvOverride,
    FinishStep, PrunePolicy, ReleaseDecision, SaveCoordinator, cache_file_path_in_dir,
    compute_cache_key, env_allows_cache, parse_env_override, read_cache_file,
    should_open_disk_cache, step_cache_handle, sync_cache_payload,
};

#[cfg(target_os = "linux")]
fn nvidia_gl_cache_env() -> Option<String> {
    rune_core::env::var("__GL_SHADER_DISK_CACHE")
}

#[cfg(target_os = "android")]
fn nvidia_gl_cache_env() -> Option<String> {
    None
}

#[cfg(target_os = "android")]
fn current_app_identity() -> Option<&'static str> {
    None
}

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
    initial_data: Option<&[u8]>,
) -> wgpu::PipelineCache {
    // SAFETY: `Features::PIPELINE_CACHE` was verified when opening `DeviceDiskCache` for `device`.
    // When `initial_data` is `Some`, the bytes were loaded from the user's/app's cache directory
    // without following symlinks, passed bounded regular-file size checks, matched `MAGIC`,
    // matched the BLAKE3 adapter/driver/UUID/shader key, and matched their BLAKE3 payload
    // checksum. `fallback: true` instructs wgpu to initialize an empty cache cleanly if the driver
    // or wgpu header rejects it.
    unsafe {
        device.create_pipeline_cache(&wgpu::PipelineCacheDescriptor {
            label: Some("rune-vk-pipeline-cache"),
            data: initial_data,
            fallback: true,
        })
    }
}

/// Action returned by [`DeviceDiskCache::request_release`] for the caller to run outside `store`.
pub(crate) enum DiskReleaseAction {
    /// Nothing to drop or flush (already released, deferred to an in-flight save, or shutting down).
    None,
    /// Transitioned `Open -> Released`; drop this `wgpu::PipelineCache` outside the store lock.
    DropOutsideLock(wgpu::PipelineCache),
    /// Unsaved pipelines exist; kick off an async flush that releases the handle once saved.
    FlushThenRelease([u8; 32], Arc<SaveCoordinator>),
}

/// Per-device Vulkan `wgpu::PipelineCache` paired with its persistence key and async save
/// coordinator. Held inside `DevicePipelineCache`'s store so device drop or loss releases the
/// `wgpu::PipelineCache` handle before `wgpu::Device` drops, and `drop_shader_modules()` releases
/// the handle after flushing until another pipeline compiles lazily.
pub(crate) struct DeviceDiskCache {
    handle: CacheHandleState<wgpu::PipelineCache>,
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
    /// Returns `None` on non-Vulkan backends, when `Features::PIPELINE_CACHE` is absent, when
    /// disabled via `RUNE_PIPELINE_CACHE=off` or `App::pipeline_cache(false)` /
    /// `set_pipeline_cache(false)`, or on Linux proprietary NVIDIA where the driver's own shader
    /// disk cache already persists compiled binaries without pinning ~12.4 MiB per warm start.
    pub(crate) fn open(adapter: &wgpu::Adapter, device: &wgpu::Device) -> Option<Self> {
        let env_override =
            parse_env_override(rune_core::env::var("RUNE_PIPELINE_CACHE").as_deref());
        let api_enabled = crate::render::device::pipeline_cache_enabled();
        if matches!(env_override, EnvOverride::ForceOff)
            || (matches!(env_override, EnvOverride::Default) && !api_enabled)
        {
            return None;
        }
        let info = adapter.get_info();
        if info.backend != wgpu::Backend::Vulkan
            || !device.features().contains(wgpu::Features::PIPELINE_CACHE)
        {
            return None;
        }
        let gl_cache = nvidia_gl_cache_env();
        if !should_open_disk_cache(
            env_override,
            api_enabled,
            cfg!(target_os = "linux"),
            info.vendor,
            &info.driver,
            &info.driver_info,
            gl_cache.as_deref(),
        ) {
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
        let (cache, initial_hash) = Self::reopen_handle(device, &key);
        Some(Self {
            handle: CacheHandleState::Open(cache),
            key,
            coordinator: Arc::new(SaveCoordinator::new(initial_hash)),
        })
    }

    /// Loads `vk-*.bin` (if valid) and opens a fresh `wgpu::PipelineCache` outside all locks.
    pub(crate) fn reopen_handle(
        device: &wgpu::Device,
        key: &[u8; 32],
    ) -> (wgpu::PipelineCache, Option<[u8; 32]>) {
        let loaded = platform_cache_dir()
            .and_then(|dir| read_cache_file(&cache_file_path_in_dir(&dir, key), key));
        let (initial_data, initial_hash) = match loaded {
            Some((bytes, hash)) => (Some(bytes), Some(hash)),
            None => (None, None),
        };
        (create_wgpu_pipeline_cache(device, initial_data.as_deref()), initial_hash)
    }

    /// Attempts to acquire the live `wgpu::PipelineCache` handle; returns `Err(key)` when the
    /// handle is currently `Released` and must be reopened outside locks via [`Self::reopen_handle`].
    pub(crate) fn try_acquire(&mut self) -> Result<wgpu::PipelineCache, [u8; 32]> {
        match step_cache_handle(&mut self.handle, CacheHandleEvent::Acquire) {
            CacheHandleEffect::Use { handle, .. } => {
                self.coordinator.note_acquire();
                Ok(handle)
            }
            CacheHandleEffect::Reopen => Err(self.key),
            _ => unreachable!("Acquire only yields Use or Reopen"),
        }
    }

    /// Installs a handle reopened outside locks, returning `(handle_to_use, optional_discard)` so
    /// any race-losing handle is dropped outside the mutex.
    pub(crate) fn install_reopened(
        &mut self,
        fresh: wgpu::PipelineCache,
        loaded_hash: Option<[u8; 32]>,
    ) -> (wgpu::PipelineCache, Option<wgpu::PipelineCache>) {
        match step_cache_handle(&mut self.handle, CacheHandleEvent::InstallReopened(fresh)) {
            CacheHandleEffect::Use { handle, discard } => {
                if discard.is_none() {
                    self.coordinator.note_reopened(loaded_hash);
                } else {
                    self.coordinator.note_acquire();
                }
                (handle, discard)
            }
            _ => unreachable!("InstallReopened only yields Use"),
        }
    }

    /// Returns a clone of the handle only if currently `Open` (used by the background save worker,
    /// which never reopens a released handle).
    pub(crate) fn snapshot_if_open(&self) -> Option<wgpu::PipelineCache> {
        match &self.handle {
            CacheHandleState::Open(pc) => Some(pc.clone()),
            CacheHandleState::Released => None,
        }
    }

    #[cfg(test)]
    pub(crate) fn is_handle_open(&self) -> bool {
        matches!(self.handle, CacheHandleState::Open(_))
    }

    pub(crate) fn mark_dirty(&self) {
        self.coordinator.mark_dirty();
    }

    pub(crate) fn has_pending(&self) -> bool {
        self.coordinator.has_pending()
    }

    pub(crate) fn coordinator(&self) -> Arc<SaveCoordinator> {
        Arc::clone(&self.coordinator)
    }

    /// Returns the lightweight `(key, coordinator)` handle so callers can spawn the async
    /// save worker after releasing the device-cache mutex.
    pub(crate) fn save_handle(&self) -> ([u8; 32], Arc<SaveCoordinator>) {
        (self.key, Arc::clone(&self.coordinator))
    }

    /// Requests releasing the `wgpu::PipelineCache` handle on `trim_unused()` / `give_back()`.
    pub(crate) fn request_release(&mut self) -> DiskReleaseAction {
        if matches!(self.handle, CacheHandleState::Released) {
            return DiskReleaseAction::None;
        }
        match self.coordinator.request_release() {
            ReleaseDecision::ReleaseNow => {
                match step_cache_handle(
                    &mut self.handle,
                    CacheHandleEvent::Release { can_release_now: true },
                ) {
                    CacheHandleEffect::DropOutsideLock(pc) => DiskReleaseAction::DropOutsideLock(pc),
                    _ => DiskReleaseAction::None,
                }
            }
            ReleaseDecision::FlushThenRelease => {
                let (key, coord) = self.save_handle();
                DiskReleaseAction::FlushThenRelease(key, coord)
            }
            ReleaseDecision::DeferredToInFlightSave | ReleaseDecision::ShuttingDown => {
                DiskReleaseAction::None
            }
        }
    }

    /// Releases the `wgpu::PipelineCache` handle after a save drained, only if `ticket` is still
    /// current (no new `Acquire` or `mark_dirty` intervened).
    pub(crate) fn release_for_ticket(&mut self, ticket: u64) -> Option<wgpu::PipelineCache> {
        if !self.coordinator.can_release_for_ticket(ticket) {
            return None;
        }
        match step_cache_handle(&mut self.handle, CacheHandleEvent::SaveDrained) {
            CacheHandleEffect::DropOutsideLock(pc) => Some(pc),
            _ => None,
        }
    }

    /// Spawns a single background save worker when new pipelines were compiled and a valid
    /// cache directory is resolved. `snapshot` retrieves a fresh `PipelineCache::get_data()`
    /// blob via a weak device-cache reference so no strong GPU handles are held across I/O;
    /// `on_release` drops the driver handle outside locks if a deferred release was armed.
    pub(crate) fn flush_async_with_release(
        key: [u8; 32],
        coordinator: Arc<SaveCoordinator>,
        release_when_idle: bool,
        snapshot: impl Fn() -> Option<Vec<u8>> + Send + 'static,
        on_release: impl Fn(u64) + Send + 'static,
    ) {
        if !env_allows_cache(rune_core::env::var("RUNE_PIPELINE_CACHE").as_deref()) {
            return;
        }
        let Some(dir) = platform_cache_dir() else {
            return;
        };
        let first_gen = match coordinator.try_begin_spawn_for(release_when_idle) {
            BeginSpawn::Spawn(gen_id) => gen_id,
            BeginSpawn::AlreadyCleanRelease(ticket) => {
                on_release(ticket);
                return;
            }
            BeginSpawn::Skip => return,
        };
        let policy = platform_prune_policy();
        let thread_coord = Arc::clone(&coordinator);
        let spawn = std::thread::Builder::new().name("rune-vk-cache-save".into()).spawn(move || {
            let coordinator = thread_coord;
            let mut guard = FlushGuard { coordinator: Arc::clone(&coordinator), armed: true };
            let mut current = Some(first_gen);
            while let Some(gen_id) = current {
                if coordinator.is_shutdown() {
                    return;
                }
                let persisted = match snapshot() {
                    Some(bytes) => {
                        if coordinator.is_shutdown() {
                            return;
                        }
                        sync_cache_payload(&dir, &key, &bytes, policy, &coordinator)
                    }
                    None => None,
                };
                match coordinator.finish_step_with_release(gen_id, persisted) {
                    FinishStep::Continue(next) => current = Some(next),
                    FinishStep::Done { release_ticket } => {
                        guard.armed = false;
                        if let Some(ticket) = release_ticket {
                            on_release(ticket);
                        }
                        return;
                    }
                }
            }
            guard.armed = false;
        });
        coordinator.finish_spawn(spawn.ok());
    }
}