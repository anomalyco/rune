//! Persistent `wgpu::PipelineCache` handle acquisition (split `vku-`/`vk-` Vulkan caches on
//! Android/Linux and `MTLBinaryArchive` on macOS) with lazy reopen from disk, RAII internal
//! compile borrows, external clone pinning, dirty tracking, asynchronous flushing, and
//! idle-rest/park release for [`DevicePipelineCache`].

#[cfg(any(target_os = "android", target_os = "linux", target_os = "macos", target_os = "windows"))]
use std::sync::Arc;

#[cfg(any(target_os = "android", target_os = "linux", target_os = "macos", target_os = "windows"))]
use super::super::vulkan_cache::{
    AcquireMode, DeviceDiskCache, DiskReleaseAction, InstallReopenedResult, SaveCoordinator,
    VulkanCacheTier, VulkanDiskCaches,
};
#[cfg(any(target_os = "android", target_os = "linux", target_os = "macos", target_os = "windows"))]
use super::{CacheHandle, DevicePipelineCache, for_device};

/// RAII borrow guard for an internal render pipeline compilation against a device's persistent
/// `wgpu::PipelineCache`. Keeps `active_borrows > 0` until dropped (after
/// `note_pipeline_compiled` / `note_uber_pipeline_compiled`) so concurrent `give_back()` /
/// `clear_for_park()` cannot detach the driver cache mid-compile.
pub struct PipelineCacheGuard {
    cache: rune_gpu::PipelineCache,
    #[cfg(any(target_os = "android", target_os = "linux", target_os = "macos", target_os = "windows"))]
    coordinator: Arc<SaveCoordinator>,
}

impl std::ops::Deref for PipelineCacheGuard {
    type Target = rune_gpu::PipelineCache;

    fn deref(&self) -> &Self::Target {
        &self.cache
    }
}

impl Drop for PipelineCacheGuard {
    fn drop(&mut self) {
        #[cfg(any(target_os = "android", target_os = "linux", target_os = "macos", target_os = "windows"))]
        self.coordinator.end_borrow();
    }
}

#[cfg(any(target_os = "android", target_os = "linux", target_os = "windows"))]
const ACTIVE_TIERS: [VulkanCacheTier; 2] = [VulkanCacheTier::Uber, VulkanCacheTier::Auxiliary];

#[cfg(target_os = "macos")]
const ACTIVE_TIERS: [VulkanCacheTier; 1] = [VulkanCacheTier::Auxiliary];

#[cfg(any(target_os = "android", target_os = "linux", target_os = "macos", target_os = "windows"))]
impl DevicePipelineCache {
    pub(super) fn install_disk_caches(&self, caches: VulkanDiskCaches) {
        #[cfg(any(target_os = "android", target_os = "linux", target_os = "windows"))]
        drop(self.write(|s| std::mem::replace(&mut s.disk_caches, caches)));
        #[cfg(target_os = "macos")]
        {
            let VulkanDiskCaches { uber, aux } = caches;
            drop(uber);
            let displaced = std::mem::replace(
                &mut *self.metal_disk_cache.lock().unwrap_or_else(|e| e.into_inner()),
                aux,
            );
            drop(displaced);
        }
    }

    fn read_disk_cache<R>(
        &self,
        tier: VulkanCacheTier,
        f: impl FnOnce(Option<&DeviceDiskCache>) -> R,
    ) -> Option<R> {
        #[cfg(any(target_os = "android", target_os = "linux", target_os = "windows"))]
        {
            self.read(|store| f(store.disk_caches.get(tier)))
        }
        #[cfg(target_os = "macos")]
        {
            let _ = tier;
            if self.is_evicted() {
                return None;
            }
            let guard = self.metal_disk_cache.lock().unwrap_or_else(|e| e.into_inner());
            if self.is_evicted() {
                return None;
            }
            Some(f(guard.as_ref()))
        }
    }

    fn write_disk_cache<R>(
        &self,
        tier: VulkanCacheTier,
        f: impl FnOnce(Option<&mut DeviceDiskCache>) -> R,
    ) -> Option<R> {
        #[cfg(any(target_os = "android", target_os = "linux", target_os = "windows"))]
        {
            self.write(|store| f(store.disk_caches.get_mut(tier)))
        }
        #[cfg(target_os = "macos")]
        {
            let _ = tier;
            if self.is_evicted() {
                return None;
            }
            let mut guard = self.metal_disk_cache.lock().unwrap_or_else(|e| e.into_inner());
            if self.is_evicted() {
                return None;
            }
            Some(f(guard.as_mut()))
        }
    }
}

#[cfg(any(target_os = "android", target_os = "linux", target_os = "macos", target_os = "windows"))]
fn flush_disk_cache_async(
    cache: &CacheHandle,
    tier: VulkanCacheTier,
    key: [u8; 32],
    coordinator: Arc<SaveCoordinator>,
    release_ticket: Option<u64>,
) {
    let weak_snap = CacheHandle::downgrade(cache);
    let weak_rel = CacheHandle::downgrade(cache);
    DeviceDiskCache::flush_async_with_release(
        tier,
        key,
        coordinator,
        release_ticket,
        move || {
            let strong = weak_snap.upgrade()?;
            if strong.is_evicted() {
                return None;
            }
            let pc = strong
                .read_disk_cache(tier, |dc| dc.and_then(DeviceDiskCache::snapshot_if_open))
                .flatten()?;
            drop(strong);
            pc.get_data()
        },
        move |ticket| {
            let Some(strong) = weak_rel.upgrade() else {
                return;
            };
            let dropped = strong
                .write_disk_cache(tier, |dc| dc.and_then(|dc| dc.release_for_ticket(ticket)))
                .flatten();
            drop(dropped);
        },
    );
}

#[cfg(any(target_os = "android", target_os = "linux", target_os = "macos", target_os = "windows"))]
fn acquire_disk_cache(
    device: &rune_gpu::Device,
    tier: VulkanCacheTier,
    mode: AcquireMode,
) -> Option<(rune_gpu::PipelineCache, Arc<SaveCoordinator>)> {
    let cache = for_device(device)?;
    let acquire = cache.write_disk_cache(tier, |dc| dc.map(|dc| dc.try_acquire(mode)))??;
    let (mut key, mut observed_reopen_gen) = match acquire {
        Ok(pair) => return Some(pair),
        Err(reopen) => reopen,
    };
    loop {
        if cache.is_evicted() {
            return None;
        }
        let mut fresh = Some(DeviceDiskCache::reopen_handle_with_probe(device, &key, tier));
        let res = cache.write_disk_cache(tier, |dc| {
            let dc = dc?;
            let (reopened, probe) = fresh.take()?;
            Some(dc.install_reopened_with_probe(reopened, probe, observed_reopen_gen, mode))
        });
        match res {
            Some(Some(InstallReopenedResult::Installed { cache: pc, coordinator, discard })) => {
                drop((discard, fresh));
                return Some((pc, coordinator));
            }
            Some(Some(InstallReopenedResult::RetryStale {
                discard,
                key: next_key,
                reopen_gen: next_gen,
            })) => {
                drop((discard, fresh));
                key = next_key;
                observed_reopen_gen = next_gen;
            }
            _ => {
                drop(fresh);
                return None;
            }
        }
    }
}

#[cfg(any(target_os = "android", target_os = "linux", target_os = "macos", target_os = "windows"))]
impl DevicePipelineCache {
    /// Releases each persistent `wgpu::PipelineCache` handle (uber and auxiliary independently on
    /// Vulkan; single archive on macOS) once flushed to disk so idle or parked processes do not
    /// retain driver compiler memory.
    pub fn release_disk_cache(self: &Arc<Self>) {
        for tier in ACTIVE_TIERS {
            let action = self
                .write_disk_cache(tier, |dc| {
                    dc.map_or(DiskReleaseAction::None, DeviceDiskCache::request_release)
                })
                .unwrap_or(DiskReleaseAction::None);
            match action {
                DiskReleaseAction::None => {}
                DiskReleaseAction::DropOutsideLock(pc) => drop(pc),
                DiskReleaseAction::FlushThenRelease(key, coordinator, ticket) => {
                    flush_disk_cache_async(self, tier, key, coordinator, Some(ticket));
                }
            }
        }
    }

    /// Test-only: `None` when no persistent disk cache is active for this device, `Some(true)`
    /// while any tier's `wgpu::PipelineCache` handle is open, `Some(false)` once all tiers are
    /// released.
    #[cfg(any(test, feature = "test-hooks"))]
    pub fn disk_cache_handle_open(&self) -> Option<bool> {
        let mut any_present = false;
        let mut any_open = false;
        for tier in ACTIVE_TIERS {
            if let Some(open) = self.read_disk_cache(tier, |dc| dc.map(DeviceDiskCache::is_handle_open)).flatten() {
                any_present = true;
                any_open |= open;
            }
        }
        any_present.then_some(any_open)
    }
}

/// Borrows the device's persistent auxiliary `wgpu::PipelineCache` (`vk-*.bin` on Vulkan, single
/// Metal archive on macOS) for secondary, pinned, or effect pipeline compilation.
pub fn borrow_pipeline_cache(device: &rune_gpu::Device) -> Option<PipelineCacheGuard> {
    #[cfg(any(target_os = "android", target_os = "linux", target_os = "macos", target_os = "windows"))]
    {
        acquire_disk_cache(device, VulkanCacheTier::Auxiliary, AcquireMode::InternalBorrow)
            .map(|(cache, coordinator)| PipelineCacheGuard { cache, coordinator })
    }
    #[cfg(not(any(target_os = "android", target_os = "linux", target_os = "macos", target_os = "windows")))]
    {
        let _ = device;
        None
    }
}

/// Borrows the device's persistent uber `wgpu::PipelineCache` (`vku-*.bin` on Android/Linux Vulkan,
/// falling back cleanly to the single Metal archive on macOS) for Classic/Windfoil uber and
/// `FillPass` pipeline compilation.
pub fn borrow_uber_pipeline_cache(device: &rune_gpu::Device) -> Option<PipelineCacheGuard> {
    #[cfg(any(target_os = "android", target_os = "linux", target_os = "macos", target_os = "windows"))]
    {
        acquire_disk_cache(device, VulkanCacheTier::Uber, AcquireMode::InternalBorrow)
            .map(|(cache, coordinator)| PipelineCacheGuard { cache, coordinator })
    }
    #[cfg(not(any(target_os = "android", target_os = "linux", target_os = "macos", target_os = "windows")))]
    {
        let _ = device;
        None
    }
}

/// Returns a long-lived clone of the device's persistent auxiliary `wgpu::PipelineCache` for
/// external callers (`Gpu::pipeline_cache`, `Frame::pipeline_cache`), pinning the store's handle
/// open so `give_back()` does not detach while companion renderers still compile into the clone.
pub fn wgpu_pipeline_cache(device: &rune_gpu::Device) -> Option<rune_gpu::PipelineCache> {
    #[cfg(any(target_os = "android", target_os = "linux", target_os = "macos", target_os = "windows"))]
    {
        acquire_disk_cache(device, VulkanCacheTier::Auxiliary, AcquireMode::ExternalPin)
            .map(|(cache, _)| cache)
    }
    #[cfg(not(any(target_os = "android", target_os = "linux", target_os = "macos", target_os = "windows")))]
    {
        let _ = device;
        None
    }
}

#[cfg(any(target_os = "android", target_os = "linux", target_os = "macos", target_os = "windows"))]
fn note_tier_compiled(device: &rune_gpu::Device, tier: VulkanCacheTier) {
    if let Some(cache) = for_device(device) {
        cache.read_disk_cache(tier, |dc| {
            if let Some(dc) = dc {
                dc.note_compiled();
            }
        });
    }
}

/// Marks that a new auxiliary render pipeline was created against `device`'s persistent cache.
pub fn note_pipeline_compiled(device: &rune_gpu::Device) {
    #[cfg(any(target_os = "android", target_os = "linux", target_os = "macos", target_os = "windows"))]
    note_tier_compiled(device, VulkanCacheTier::Auxiliary);
    #[cfg(not(any(target_os = "android", target_os = "linux", target_os = "macos", target_os = "windows")))]
    let _ = device;
}

/// Marks that a new uber or `FillPass` render pipeline was created against `device`'s uber cache.
pub fn note_uber_pipeline_compiled(device: &rune_gpu::Device) {
    #[cfg(any(target_os = "android", target_os = "linux", target_os = "macos", target_os = "windows"))]
    note_tier_compiled(device, VulkanCacheTier::Uber);
    #[cfg(not(any(target_os = "android", target_os = "linux", target_os = "macos", target_os = "windows")))]
    let _ = device;
}

/// Schedules single-flight asynchronous saves of every dirty persistent `PipelineCache` tier on
/// `device` (both `uber` and `aux` independently on Android/Linux Vulkan; Metal archive on macOS).
pub fn flush_pipeline_cache_async(device: &rune_gpu::Device) {
    #[cfg(any(target_os = "android", target_os = "linux", target_os = "macos", target_os = "windows"))]
    if let Some(cache) = for_device(device) {
        for tier in ACTIVE_TIERS {
            if let Some((key, coordinator)) = cache
                .read_disk_cache(tier, |dc| {
                    dc.inspect(|dc| {
                        dc.sync_metal_epoch();
                    })
                    .filter(|dc| dc.has_pending())
                    .map(DeviceDiskCache::save_handle)
                })
                .flatten()
            {
                flush_disk_cache_async(&cache, tier, key, coordinator, None);
            }
        }
    }
    #[cfg(not(any(target_os = "android", target_os = "linux", target_os = "macos", target_os = "windows")))]
    let _ = device;
}

/// Schedules saves of every dirty persistent `PipelineCache` tier on `device` and waits up to
/// `timeout` (shared across active tiers, with all registry and cache locks dropped) for every
/// active save worker to settle. Returns `true` when every tier is idle or shut down (or no disk
/// cache is registered), and `false` if `timeout` elapsed while a save remained in flight.
#[cfg(any(target_os = "android", target_os = "linux", target_os = "macos", target_os = "windows"))]
#[doc(hidden)]
pub fn flush_pipeline_cache_sync(device: &rune_gpu::Device, timeout: std::time::Duration) -> bool {
    flush_pipeline_cache_async(device);
    let Some(cache) = for_device(device) else {
        return true;
    };
    let coordinators = ACTIVE_TIERS.map(|tier| {
        cache
            .read_disk_cache(tier, |dc| dc.map(DeviceDiskCache::coordinator))
            .flatten()
    });
    drop(cache);
    let started = rune_core::time::now();
    for coordinator in coordinators.into_iter().flatten() {
        if !coordinator.wait_until_flushed(timeout.saturating_sub(started.elapsed())) {
            return false;
        }
    }
    true
}

/// No-op on targets without persistent pipeline cache disk archives.
#[cfg(not(any(target_os = "android", target_os = "linux", target_os = "macos", target_os = "windows")))]
#[doc(hidden)]
pub fn flush_pipeline_cache_sync(_device: &rune_gpu::Device, _timeout: std::time::Duration) -> bool {
    true
}

/// Returns `true` when `device` has a persistent `wgpu::PipelineCache` initialized from a
/// genuinely non-empty loaded disk blob (not a freshly created empty cache).
pub(crate) fn has_loaded_disk_cache(device: &rune_gpu::Device) -> bool {
    #[cfg(any(target_os = "android", target_os = "linux", target_os = "macos", target_os = "windows"))]
    {
        let Some(cache) = for_device(device) else {
            return false;
        };
        ACTIVE_TIERS.iter().any(|&tier| {
            cache
                .read_disk_cache(tier, |dc| dc.is_some_and(DeviceDiskCache::has_loaded_blob))
                .unwrap_or(false)
        })
    }
    #[cfg(not(any(target_os = "android", target_os = "linux", target_os = "macos", target_os = "windows")))]
    {
        let _ = device;
        false
    }
}