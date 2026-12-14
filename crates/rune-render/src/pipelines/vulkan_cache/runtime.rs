//! Live `wgpu::PipelineCache` handle management and background save thread for Android, Linux
//! desktop (Vulkan), and macOS (`MTLBinaryArchive`).

use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

use super::{
    BeginSpawn, CacheHandleEffect, CacheHandleEvent, CacheHandleState, CacheKeyInput, EnvOverride,
    FinishSpawnAction, FinishStep, PrunePolicy, ReleaseDecision, SaveCoordinator, SyncOutcome,
    cache_file_path_in_dir_with_prefix, compute_cache_key, parse_env_override, read_cache_file,
    should_open_disk_cache, step_cache_handle, sync_cache_payload_with_prefix,
};

fn pipeline_cache_env_override() -> EnvOverride {
    static OVERRIDE: OnceLock<EnvOverride> = OnceLock::new();
    *OVERRIDE
        .get_or_init(|| parse_env_override(rune_core::env::var("RUNE_PIPELINE_CACHE").as_deref()))
}

#[cfg(target_os = "linux")]
fn nvidia_gl_cache_env() -> Option<&'static str> {
    static VALUE: OnceLock<Option<Box<str>>> = OnceLock::new();
    VALUE
        .get_or_init(|| rune_core::env::var("__GL_SHADER_DISK_CACHE").map(String::into_boxed_str))
        .as_deref()
}

#[cfg(not(target_os = "linux"))]
fn nvidia_gl_cache_env() -> Option<&'static str> {
    None
}

#[cfg(target_os = "android")]
fn current_app_identity() -> Option<&'static str> {
    None
}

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
const fn platform_prune_policy() -> PrunePolicy {
    PrunePolicy::Private
}

#[cfg(target_os = "linux")]
const fn platform_prune_policy() -> PrunePolicy {
    PrunePolicy::Shared {
        max_bins: super::LINUX_MAX_CACHE_FILES,
    }
}

#[cfg(target_os = "macos")]
const fn platform_prune_policy() -> PrunePolicy {
    PrunePolicy::Shared {
        max_bins: super::MACOS_MAX_CACHE_FILES,
    }
}

const fn platform_file_prefix() -> &'static str {
    #[cfg(target_os = "macos")]
    {
        super::METAL_FILE_PREFIX
    }
    #[cfg(not(target_os = "macos"))]
    {
        super::VULKAN_FILE_PREFIX
    }
}

const fn platform_cache_label() -> &'static str {
    #[cfg(target_os = "macos")]
    {
        "rune-mtl-pipeline-cache"
    }
    #[cfg(not(target_os = "macos"))]
    {
        "rune-vk-pipeline-cache"
    }
}

const fn platform_save_thread_name() -> &'static str {
    #[cfg(target_os = "macos")]
    {
        "rune-mtl-cache-save"
    }
    #[cfg(not(target_os = "macos"))]
    {
        "rune-vk-cache-save"
    }
}

fn current_shader_fingerprint() -> &'static str {
    static FINGERPRINT: OnceLock<Box<str>> = OnceLock::new();
    FINGERPRINT
        .get_or_init(|| {
            let mut h = blake3::Hasher::new();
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
fn backend_device_props(adapter: &wgpu::Adapter) -> (u32, u32, [u8; 16]) {
    // SAFETY: borrows the Vulkan HAL adapter only to copy its immutable
    // `VkPhysicalDeviceProperties` value (API version, driver version, pipeline cache UUID).
    if let Some(hal) = unsafe { adapter.as_hal::<wgpu::hal::api::Vulkan>() } {
        let props = hal.physical_device_capabilities().properties();
        return (
            props.api_version,
            props.driver_version,
            props.pipeline_cache_uuid,
        );
    }
    (0, 0, [0u8; 16])
}

#[cfg(target_os = "macos")]
fn backend_device_props(_adapter: &wgpu::Adapter) -> (u32, u32, [u8; 16]) {
    // Rune's native Metal cache header (`RUNEMPC1`) additionally keys the `MTLBinaryArchive`
    // payload on `MTLDevice::name` and `NSProcessInfo::operatingSystemVersionString`.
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
    // checksum. `fallback: true` instructs wgpu/Metal to initialize an empty cache cleanly if the
    // driver or archive header rejects it.
    unsafe {
        device.create_pipeline_cache(&wgpu::PipelineCacheDescriptor {
            label: Some(platform_cache_label()),
            data: initial_data,
            fallback: true,
        })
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
        cache: wgpu::PipelineCache,
        coordinator: Arc<SaveCoordinator>,
        discard: Option<wgpu::PipelineCache>,
    },
    /// A newer disk save completed while reopening; drop `discard` outside the lock and re-read.
    RetryStale {
        discard: wgpu::PipelineCache,
        key: [u8; 32],
        reopen_gen: u64,
    },
}

/// Action returned by [`DeviceDiskCache::request_release`] for the caller to run outside `store`.
pub enum DiskReleaseAction {
    /// Nothing to drop or flush (already released, pinned, deferred to in-flight save, or shutting down).
    None,
    /// Transitioned `Open -> Released`; drop this `wgpu::PipelineCache` outside the store lock.
    DropOutsideLock(wgpu::PipelineCache),
    /// Unsaved pipelines exist; kick off an async flush that releases the handle for `ticket`.
    FlushThenRelease([u8; 32], Arc<SaveCoordinator>, u64),
}

/// Per-device Vulkan `wgpu::PipelineCache` paired with its persistence key and async save
/// coordinator. Held inside `DevicePipelineCache`'s store so device drop or loss releases the
/// `wgpu::PipelineCache` handle before `wgpu::Device` drops, and `give_back()` / `clear_for_park()`
/// releases the handle after flushing until another pipeline compiles lazily.
pub struct DeviceDiskCache {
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
    pub fn open(adapter: &wgpu::Adapter, device: &wgpu::Device) -> Option<Self> {
        let env_override = pipeline_cache_env_override();
        let api_enabled = super::pipeline_cache_enabled();
        if matches!(env_override, EnvOverride::ForceOff)
            || (matches!(env_override, EnvOverride::Default) && !api_enabled)
        {
            return None;
        }
        let info = adapter.get_info();
        let expected_backend = if cfg!(target_os = "macos") {
            wgpu::Backend::Metal
        } else {
            wgpu::Backend::Vulkan
        };
        if info.backend != expected_backend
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
            gl_cache,
        ) {
            return None;
        }
        let (api_version, driver_version, pipeline_cache_uuid) = backend_device_props(adapter);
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
    pub fn reopen_handle(
        device: &wgpu::Device,
        key: &[u8; 32],
    ) -> (wgpu::PipelineCache, Option<[u8; 32]>) {
        let prefix = platform_file_prefix();
        let loaded = platform_cache_dir().and_then(|dir| {
            read_cache_file(&cache_file_path_in_dir_with_prefix(&dir, prefix, key), key)
        });
        let (initial_data, initial_hash) = match loaded {
            Some((bytes, hash)) => (Some(bytes), Some(hash)),
            None => (None, None),
        };
        (
            create_wgpu_pipeline_cache(device, initial_data.as_deref()),
            initial_hash,
        )
    }

    /// Attempts to acquire the live `wgpu::PipelineCache` handle; returns `Err((key, reopen_gen))`
    /// when `Released` so the caller can reopen outside locks via [`Self::reopen_handle`].
    pub fn try_acquire(
        &mut self,
        mode: AcquireMode,
    ) -> Result<(wgpu::PipelineCache, Arc<SaveCoordinator>), ([u8; 32], u64)> {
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
        fresh: wgpu::PipelineCache,
        loaded_hash: Option<[u8; 32]>,
        observed_reopen_gen: u64,
        mode: AcquireMode,
    ) -> InstallReopenedResult {
        let current_reopen_gen = self.coordinator.reopen_gen();
        let stale = current_reopen_gen != observed_reopen_gen;
        match step_cache_handle(
            &mut self.handle,
            CacheHandleEvent::InstallReopened {
                handle: fresh,
                stale,
            },
        ) {
            CacheHandleEffect::Use { handle, discard } => {
                if discard.is_none() {
                    self.coordinator.note_reopened(
                        loaded_hash,
                        observed_reopen_gen,
                        matches!(mode, AcquireMode::ExternalPin),
                    );
                } else {
                    match mode {
                        AcquireMode::InternalBorrow => self.coordinator.begin_borrow(),
                        AcquireMode::ExternalPin => self.coordinator.pin_external(),
                    }
                }
                InstallReopenedResult::Installed {
                    cache: handle,
                    coordinator: Arc::clone(&self.coordinator),
                    discard,
                }
            }
            CacheHandleEffect::RetryReopen { discard } => InstallReopenedResult::RetryStale {
                discard,
                key: self.key,
                reopen_gen: current_reopen_gen,
            },
            _ => unreachable!("InstallReopened only yields Use or RetryReopen"),
        }
    }

    /// Returns a clone of the handle only if currently `Open` (used by the background save worker,
    /// which never reopens a released handle).
    pub fn snapshot_if_open(&self) -> Option<wgpu::PipelineCache> {
        match &self.handle {
            CacheHandleState::Open(pc) => Some(pc.clone()),
            CacheHandleState::Released => None,
        }
    }

    pub fn is_handle_open(&self) -> bool {
        matches!(self.handle, CacheHandleState::Open(_))
    }

    pub fn mark_dirty(&self) {
        self.coordinator.mark_dirty();
    }

    pub fn has_pending(&self) -> bool {
        self.coordinator.has_pending()
    }

    pub fn coordinator(&self) -> Arc<SaveCoordinator> {
        Arc::clone(&self.coordinator)
    }

    /// Returns the lightweight `(key, coordinator)` handle so callers can spawn the async
    /// save worker after releasing the device-cache mutex.
    pub fn save_handle(&self) -> ([u8; 32], Arc<SaveCoordinator>) {
        (self.key, Arc::clone(&self.coordinator))
    }

    /// Requests releasing the `wgpu::PipelineCache` handle on `give_back()` / `clear_for_park()`.
    pub fn request_release(&mut self) -> DiskReleaseAction {
        if matches!(self.handle, CacheHandleState::Released) {
            return DiskReleaseAction::None;
        }
        match self.coordinator.request_release() {
            ReleaseDecision::ReleaseNow => {
                match step_cache_handle(
                    &mut self.handle,
                    CacheHandleEvent::Release {
                        can_release_now: true,
                    },
                ) {
                    CacheHandleEffect::DropOutsideLock(pc) => {
                        DiskReleaseAction::DropOutsideLock(pc)
                    }
                    _ => DiskReleaseAction::None,
                }
            }
            ReleaseDecision::FlushThenRelease { ticket } => {
                let (key, coord) = self.save_handle();
                DiskReleaseAction::FlushThenRelease(key, coord, ticket)
            }
            ReleaseDecision::DeferredToInFlightSave
            | ReleaseDecision::Pinned
            | ReleaseDecision::ShuttingDown => DiskReleaseAction::None,
        }
    }

    /// Releases the `wgpu::PipelineCache` handle after a save drained, only if `ticket` is still
    /// current (no new borrow, external pin, or `mark_dirty` intervened).
    pub fn release_for_ticket(&mut self, ticket: u64) -> Option<wgpu::PipelineCache> {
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
    /// `on_release` drops the driver handle outside locks if a verified release ticket drained.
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
            if let Some(ticket) = release_ticket
                && coordinator.clear_unpersistable_dirty(ticket)
            {
                on_release(ticket);
            }
            return;
        };
        let policy = platform_prune_policy();
        let snapshot = Arc::new(snapshot);
        let on_release = Arc::new(on_release);
        let mut pending_release = release_ticket;
        loop {
            let (first_gen, prev_worker) = match coordinator.try_begin_spawn_for(pending_release) {
                BeginSpawn::Spawn {
                    gen_id,
                    prev_worker,
                } => (gen_id, prev_worker),
                BeginSpawn::AlreadyCleanRelease(ticket) => {
                    on_release(ticket);
                    return;
                }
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
            let thread_coord = Arc::clone(&coordinator);
            let thread_dir = dir.clone();
            let thread_snap = Arc::clone(&snapshot);
            let thread_rel = Arc::clone(&on_release);
            let spawn = std::thread::Builder::new()
                .name(platform_save_thread_name().into())
                .spawn(move || {
                    let coordinator = thread_coord;
                    let mut guard = FlushGuard {
                        coordinator: Arc::clone(&coordinator),
                        armed: true,
                    };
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
                                sync_cache_payload_with_prefix(
                                    &thread_dir,
                                    platform_file_prefix(),
                                    &key,
                                    &bytes,
                                    policy,
                                    &coordinator,
                                )
                            }
                            None => SyncOutcome::Failed,
                        };
                        match coordinator.finish_step_with_release(gen_id, outcome) {
                            FinishStep::Continue(next) => current = Some(next),
                            FinishStep::Done { release_ticket } => {
                                guard.armed = false;
                                if let Some(ticket) = release_ticket {
                                    thread_rel(ticket);
                                }
                                return;
                            }
                        }
                    }
                    guard.armed = false;
                });
            match coordinator.finish_spawn(spawn.ok()) {
                FinishSpawnAction::Done => return,
                FinishSpawnAction::Release(ticket) => {
                    on_release(ticket);
                    return;
                }
                FinishSpawnAction::Respawn { release_ticket } => {
                    pending_release = release_ticket;
                }
            }
        }
    }
}
