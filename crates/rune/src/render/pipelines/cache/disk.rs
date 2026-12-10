//! Vulkan `wgpu::PipelineCache` handle acquisition (with lazy reopen from disk, RAII internal
//! compile borrows, and external clone pinning), dirty tracking, asynchronous flushing, and
//! idle-rest/park handle release for [`DevicePipelineCache`].

#[cfg(any(target_os = "android", target_os = "linux"))]
use std::sync::Arc;

#[cfg(any(target_os = "android", target_os = "linux"))]
use super::super::vulkan_cache::{
    AcquireMode, DeviceDiskCache, DiskReleaseAction, InstallReopenedResult, SaveCoordinator,
};
#[cfg(any(target_os = "android", target_os = "linux"))]
use super::{CacheHandle, DevicePipelineCache, for_device};

/// RAII borrow guard for an internal render pipeline compilation against the device's persistent
/// Vulkan `wgpu::PipelineCache`. Keeps `active_borrows > 0` until dropped (after
/// `note_pipeline_compiled`) so concurrent `give_back()` / `clear_for_park()` cannot detach the
/// driver cache mid-compile.
pub(crate) struct PipelineCacheGuard {
    cache: wgpu::PipelineCache,
    #[cfg(any(target_os = "android", target_os = "linux"))]
    coordinator: Arc<SaveCoordinator>,
}

impl std::ops::Deref for PipelineCacheGuard {
    type Target = wgpu::PipelineCache;

    fn deref(&self) -> &Self::Target {
        &self.cache
    }
}

impl Drop for PipelineCacheGuard {
    fn drop(&mut self) {
        #[cfg(any(target_os = "android", target_os = "linux"))]
        self.coordinator.end_borrow();
    }
}

#[cfg(any(target_os = "android", target_os = "linux"))]
fn flush_disk_cache_async(
    cache: &CacheHandle,
    key: [u8; 32],
    coordinator: Arc<SaveCoordinator>,
    release_ticket: Option<u64>,
) {
    let weak_snap = CacheHandle::downgrade(cache);
    let weak_rel = CacheHandle::downgrade(cache);
    DeviceDiskCache::flush_async_with_release(
        key,
        coordinator,
        release_ticket,
        move || {
            let strong = weak_snap.upgrade()?;
            if strong.is_evicted() {
                return None;
            }
            let pc = strong
                .read(|store| store.disk_cache.as_ref().and_then(DeviceDiskCache::snapshot_if_open))
                .flatten()?;
            drop(strong);
            pc.get_data()
        },
        move |ticket| {
            let Some(strong) = weak_rel.upgrade() else {
                return;
            };
            let dropped = strong
                .write(|store| {
                    store.disk_cache.as_mut().and_then(|dc| dc.release_for_ticket(ticket))
                })
                .flatten();
            drop(dropped);
        },
    );
}

#[cfg(any(target_os = "android", target_os = "linux"))]
fn acquire_disk_cache(
    device: &wgpu::Device,
    mode: AcquireMode,
) -> Option<(wgpu::PipelineCache, Arc<SaveCoordinator>)> {
    let cache = for_device(device)?;
    let acquire = cache.write(|s| s.disk_cache.as_mut().map(|dc| dc.try_acquire(mode)))??;
    let (mut key, mut observed_reopen_gen) = match acquire {
        Ok(pair) => return Some(pair),
        Err(reopen) => reopen,
    };
    loop {
        if cache.is_evicted() {
            return None;
        }
        let (fresh, loaded_hash) = DeviceDiskCache::reopen_handle(device, &key);
        let mut fresh = Some(fresh);
        let res = cache.write(|s| {
            let dc = s.disk_cache.as_mut()?;
            Some(dc.install_reopened(fresh.take()?, loaded_hash, observed_reopen_gen, mode))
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

#[cfg(any(target_os = "android", target_os = "linux"))]
impl DevicePipelineCache {
    /// Releases the device's Vulkan `wgpu::PipelineCache` handle once flushed to disk so idle or
    /// parked processes do not retain driver compiler memory. Dirty caches flush asynchronously
    /// first and release once the save drains cleanly; active compile borrows and external
    /// `Gpu::pipeline_cache()` / `Frame::pipeline_cache()` clones pin the handle open.
    pub(crate) fn release_disk_cache(self: &Arc<Self>) {
        let action = self
            .write(|s| {
                s.disk_cache
                    .as_mut()
                    .map_or(DiskReleaseAction::None, DeviceDiskCache::request_release)
            })
            .unwrap_or(DiskReleaseAction::None);
        match action {
            DiskReleaseAction::None => {}
            DiskReleaseAction::DropOutsideLock(pc) => drop(pc),
            DiskReleaseAction::FlushThenRelease(key, coordinator, ticket) => {
                flush_disk_cache_async(self, key, coordinator, Some(ticket));
            }
        }
    }

    /// Test-only: `None` when no Vulkan disk cache is active for this device, `Some(true)` while
    /// its `wgpu::PipelineCache` handle is open, `Some(false)` while released.
    #[cfg(test)]
    pub(crate) fn disk_cache_handle_open(&self) -> Option<bool> {
        self.read(|s| s.disk_cache.as_ref().map(DeviceDiskCache::is_handle_open)).flatten()
    }
}

/// Borrows the device's Vulkan `wgpu::PipelineCache` for an internal pipeline build, keeping
/// `active_borrows > 0` until the guard drops so concurrent `give_back()` cannot detach the
/// handle mid-compile. Lazily reopens from `vk-*.bin` outside locks if previously released.
pub(crate) fn borrow_pipeline_cache(device: &wgpu::Device) -> Option<PipelineCacheGuard> {
    #[cfg(any(target_os = "android", target_os = "linux"))]
    {
        acquire_disk_cache(device, AcquireMode::InternalBorrow)
            .map(|(cache, coordinator)| PipelineCacheGuard { cache, coordinator })
    }
    #[cfg(not(any(target_os = "android", target_os = "linux")))]
    {
        let _ = device;
        None
    }
}

/// Returns a long-lived clone of the device's Vulkan `wgpu::PipelineCache` for external callers
/// (`Gpu::pipeline_cache`, `Frame::pipeline_cache`), pinning the store's handle open so
/// `give_back()` does not detach while companion renderers still compile into the clone.
pub(crate) fn wgpu_pipeline_cache(device: &wgpu::Device) -> Option<wgpu::PipelineCache> {
    #[cfg(any(target_os = "android", target_os = "linux"))]
    {
        acquire_disk_cache(device, AcquireMode::ExternalPin).map(|(cache, _)| cache)
    }
    #[cfg(not(any(target_os = "android", target_os = "linux")))]
    {
        let _ = device;
        None
    }
}

/// Marks that a new render pipeline was created against `device`'s Vulkan `PipelineCache`.
pub(crate) fn note_pipeline_compiled(device: &wgpu::Device) {
    #[cfg(any(target_os = "android", target_os = "linux"))]
    if let Some(cache) = for_device(device) {
        cache.read(|s| {
            if let Some(dc) = &s.disk_cache {
                dc.mark_dirty();
            }
        });
    }
    #[cfg(not(any(target_os = "android", target_os = "linux")))]
    let _ = device;
}

/// Schedules a single-flight asynchronous save of `device`'s Vulkan `PipelineCache` when new
/// pipelines have been compiled since the last save.
pub(crate) fn flush_pipeline_cache_async(device: &wgpu::Device) {
    #[cfg(any(target_os = "android", target_os = "linux"))]
    if let Some(cache) = for_device(device)
        && let Some((key, coordinator)) = cache
            .read(|s| {
                s.disk_cache
                    .as_ref()
                    .filter(|dc| dc.has_pending())
                    .map(|dc| dc.save_handle())
            })
            .flatten()
    {
        flush_disk_cache_async(&cache, key, coordinator, None);
    }
    #[cfg(not(any(target_os = "android", target_os = "linux")))]
    let _ = device;
}
