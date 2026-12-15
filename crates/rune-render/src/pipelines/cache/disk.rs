//! Persistent `wgpu::PipelineCache` handle acquisition (Vulkan on Android/Linux and
//! `MTLBinaryArchive` on macOS) with lazy reopen from disk, RAII internal compile borrows,
//! external clone pinning, dirty tracking, asynchronous flushing, and idle-rest/park release for
//! [`DevicePipelineCache`].

#[cfg(any(target_os = "android", target_os = "linux", target_os = "macos"))]
use std::sync::Arc;

#[cfg(any(target_os = "android", target_os = "linux", target_os = "macos"))]
use super::super::vulkan_cache::{
    AcquireMode, DeviceDiskCache, DiskReleaseAction, InstallReopenedResult, SaveCoordinator,
};
#[cfg(any(target_os = "android", target_os = "linux", target_os = "macos"))]
use super::{CacheHandle, DevicePipelineCache, for_device};

/// RAII borrow guard for an internal render pipeline compilation against the device's persistent
/// `wgpu::PipelineCache`. Keeps `active_borrows > 0` until dropped (after
/// `note_pipeline_compiled`) so concurrent `give_back()` / `clear_for_park()` cannot detach the
/// driver cache mid-compile.
pub struct PipelineCacheGuard {
    cache: rune_gpu::PipelineCache,
    #[cfg(any(target_os = "android", target_os = "linux", target_os = "macos"))]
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
        #[cfg(any(target_os = "android", target_os = "linux", target_os = "macos"))]
        self.coordinator.end_borrow();
    }
}

#[cfg(any(target_os = "android", target_os = "linux", target_os = "macos"))]
impl DevicePipelineCache {
    pub(super) fn install_disk_cache(&self, dc: DeviceDiskCache) {
        #[cfg(any(target_os = "android", target_os = "linux"))]
        drop(self.write(|s| s.disk_cache.replace(dc)));
        #[cfg(target_os = "macos")]
        {
            let displaced = self.metal_disk_cache.lock().unwrap_or_else(|e| e.into_inner()).replace(dc);
            drop(displaced);
        }
    }

    fn read_disk_cache<R>(&self, f: impl FnOnce(Option<&DeviceDiskCache>) -> R) -> Option<R> {
        #[cfg(any(target_os = "android", target_os = "linux"))]
        {
            self.read(|store| f(store.disk_cache.as_ref()))
        }
        #[cfg(target_os = "macos")]
        {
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

    fn write_disk_cache<R>(&self, f: impl FnOnce(Option<&mut DeviceDiskCache>) -> R) -> Option<R> {
        #[cfg(any(target_os = "android", target_os = "linux"))]
        {
            self.write(|store| f(store.disk_cache.as_mut()))
        }
        #[cfg(target_os = "macos")]
        {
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

#[cfg(any(target_os = "android", target_os = "linux", target_os = "macos"))]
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
                .read_disk_cache(|dc| dc.and_then(DeviceDiskCache::snapshot_if_open))
                .flatten()?;
            drop(strong);
            pc.get_data()
        },
        move |ticket| {
            let Some(strong) = weak_rel.upgrade() else {
                return;
            };
            let dropped = strong
                .write_disk_cache(|dc| dc.and_then(|dc| dc.release_for_ticket(ticket)))
                .flatten();
            drop(dropped);
        },
    );
}

#[cfg(any(target_os = "android", target_os = "linux", target_os = "macos"))]
fn acquire_disk_cache(
    device: &rune_gpu::Device,
    mode: AcquireMode,
) -> Option<(rune_gpu::PipelineCache, Arc<SaveCoordinator>)> {
    let cache = for_device(device)?;
    let acquire = cache.write_disk_cache(|dc| dc.map(|dc| dc.try_acquire(mode)))??;
    let (mut key, mut observed_reopen_gen) = match acquire {
        Ok(pair) => return Some(pair),
        Err(reopen) => reopen,
    };
    loop {
        if cache.is_evicted() {
            return None;
        }
        let mut fresh = Some(DeviceDiskCache::reopen_handle(device, &key));
        let res = cache.write_disk_cache(|dc| {
            let dc = dc?;
            Some(dc.install_reopened(fresh.take()?, observed_reopen_gen, mode))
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

#[cfg(any(target_os = "android", target_os = "linux", target_os = "macos"))]
impl DevicePipelineCache {
    /// Releases the device's persistent `wgpu::PipelineCache` handle once flushed to disk so idle
    /// or parked processes do not retain driver compiler memory. Dirty caches flush asynchronously
    /// first and release once the save drains cleanly; active compile borrows and external
    /// `Gpu::pipeline_cache()` / `Frame::pipeline_cache()` clones pin the handle open.
    pub fn release_disk_cache(self: &Arc<Self>) {
        let action = self
            .write_disk_cache(|dc| dc.map_or(DiskReleaseAction::None, DeviceDiskCache::request_release))
            .unwrap_or(DiskReleaseAction::None);
        match action {
            DiskReleaseAction::None => {}
            DiskReleaseAction::DropOutsideLock(pc) => drop(pc),
            DiskReleaseAction::FlushThenRelease(key, coordinator, ticket) => {
                flush_disk_cache_async(self, key, coordinator, Some(ticket));
            }
        }
    }

    /// Test-only: `None` when no persistent disk cache is active for this device, `Some(true)`
    /// while its `wgpu::PipelineCache` handle is open, `Some(false)` while released.
    #[cfg(any(test, feature = "test-hooks"))]
    pub fn disk_cache_handle_open(&self) -> Option<bool> {
        self.read_disk_cache(|dc| dc.map(DeviceDiskCache::is_handle_open)).flatten()
    }
}

/// Borrows the device's persistent `wgpu::PipelineCache` for an internal pipeline build, keeping
/// `active_borrows > 0` until the guard drops so concurrent `give_back()` cannot detach the
/// handle mid-compile. Lazily reopens from disk outside locks if previously released.
pub fn borrow_pipeline_cache(device: &rune_gpu::Device) -> Option<PipelineCacheGuard> {
    #[cfg(any(target_os = "android", target_os = "linux", target_os = "macos"))]
    {
        acquire_disk_cache(device, AcquireMode::InternalBorrow)
            .map(|(cache, coordinator)| PipelineCacheGuard { cache, coordinator })
    }
    #[cfg(not(any(target_os = "android", target_os = "linux", target_os = "macos")))]
    {
        let _ = device;
        None
    }
}

/// Returns a long-lived clone of the device's persistent `wgpu::PipelineCache` for external callers
/// (`Gpu::pipeline_cache`, `Frame::pipeline_cache`), pinning the store's handle open so
/// `give_back()` does not detach while companion renderers still compile into the clone.
pub fn wgpu_pipeline_cache(device: &rune_gpu::Device) -> Option<rune_gpu::PipelineCache> {
    #[cfg(any(target_os = "android", target_os = "linux", target_os = "macos"))]
    {
        acquire_disk_cache(device, AcquireMode::ExternalPin).map(|(cache, _)| cache)
    }
    #[cfg(not(any(target_os = "android", target_os = "linux", target_os = "macos")))]
    {
        let _ = device;
        None
    }
}

/// Marks that a new render pipeline was created against `device`'s persistent `PipelineCache`.
/// On macOS `MTLBinaryArchive`, only marks the cache dirty when a pipeline actually missed and
/// was added to the archive.
pub fn note_pipeline_compiled(device: &rune_gpu::Device) {
    #[cfg(any(target_os = "android", target_os = "linux", target_os = "macos"))]
    if let Some(cache) = for_device(device) {
        cache.read_disk_cache(|dc| {
            if let Some(dc) = dc {
                dc.note_compiled();
            }
        });
    }
    #[cfg(not(any(target_os = "android", target_os = "linux", target_os = "macos")))]
    let _ = device;
}

/// Schedules a single-flight asynchronous save of `device`'s persistent `PipelineCache` when new
/// pipelines have been compiled since the last save.
pub fn flush_pipeline_cache_async(device: &rune_gpu::Device) {
    #[cfg(any(target_os = "android", target_os = "linux", target_os = "macos"))]
    if let Some(cache) = for_device(device)
        && let Some((key, coordinator)) = cache
            .read_disk_cache(|dc| {
                dc.inspect(|dc| {
                    dc.sync_metal_epoch();
                })
                .filter(|dc| dc.has_pending())
                .map(DeviceDiskCache::save_handle)
            })
            .flatten()
    {
        flush_disk_cache_async(&cache, key, coordinator, None);
    }
    #[cfg(not(any(target_os = "android", target_os = "linux", target_os = "macos")))]
    let _ = device;
}

/// Returns `true` when `device` has a persistent `wgpu::PipelineCache` initialized from a
/// genuinely non-empty loaded disk blob (not a freshly created empty cache).
pub(crate) fn has_loaded_disk_cache(device: &rune_gpu::Device) -> bool {
    #[cfg(any(target_os = "android", target_os = "linux", target_os = "macos"))]
    {
        for_device(device)
            .and_then(|c| c.read_disk_cache(|dc| dc.is_some_and(DeviceDiskCache::has_loaded_blob)))
            .unwrap_or(false)
    }
    #[cfg(not(any(target_os = "android", target_os = "linux", target_os = "macos")))]
    {
        let _ = device;
        false
    }
}
