//! Vulkan `wgpu::PipelineCache` handle acquisition (with lazy reopen from disk), dirty tracking,
//! asynchronous flushing, and rest/trim handle release for [`DevicePipelineCache`].

#[cfg(any(target_os = "android", target_os = "linux"))]
use std::sync::Arc;

#[cfg(any(target_os = "android", target_os = "linux"))]
use super::super::vulkan_cache::{DeviceDiskCache, DiskReleaseAction, SaveCoordinator};
#[cfg(any(target_os = "android", target_os = "linux"))]
use super::{CacheHandle, DevicePipelineCache, for_device};

#[cfg(any(target_os = "android", target_os = "linux"))]
fn flush_disk_cache_async(
    cache: &CacheHandle,
    key: [u8; 32],
    coordinator: Arc<SaveCoordinator>,
    release_when_idle: bool,
) {
    let weak_snap = CacheHandle::downgrade(cache);
    let weak_rel = CacheHandle::downgrade(cache);
    DeviceDiskCache::flush_async_with_release(
        key,
        coordinator,
        release_when_idle,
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
impl DevicePipelineCache {
    /// Releases the device's Vulkan `wgpu::PipelineCache` handle once flushed to disk so idle
    /// processes do not retain driver compiler memory. Dirty caches flush asynchronously first
    /// and release once the save drains cleanly; subsequent lazy pipeline compilations reopen
    /// from `vk-*.bin` on demand.
    pub(super) fn release_disk_cache(self: &Arc<Self>) {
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
            DiskReleaseAction::FlushThenRelease(key, coordinator) => {
                flush_disk_cache_async(self, key, coordinator, true);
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

/// Returns the device's Vulkan `wgpu::PipelineCache` handle on Android and Linux desktop (or
/// `None` elsewhere, when disabled, or when `PIPELINE_CACHE` is unavailable).
///
/// If the handle was released during `trim_unused()` or `give_back()`, reopens it lazily from
/// the saved `vk-*.bin` outside `REGISTRY` and `store` locks.
pub(crate) fn wgpu_pipeline_cache(device: &wgpu::Device) -> Option<wgpu::PipelineCache> {
    #[cfg(any(target_os = "android", target_os = "linux"))]
    {
        let cache = for_device(device)?;
        let acquire = cache.write(|s| s.disk_cache.as_mut().map(DeviceDiskCache::try_acquire))??;
        let key = match acquire {
            Ok(pc) => return Some(pc),
            Err(key) => key,
        };
        if cache.is_evicted() {
            return None;
        }
        let (fresh, loaded_hash) = DeviceDiskCache::reopen_handle(device, &key);
        let mut fresh = Some(fresh);
        let installed = cache.write(|s| {
            let dc = s.disk_cache.as_mut()?;
            Some(dc.install_reopened(fresh.take().expect("fresh taken once"), loaded_hash))
        });
        match installed {
            Some(Some((pc, discard))) => {
                drop((discard, fresh));
                Some(pc)
            }
            _ => {
                drop(fresh);
                None
            }
        }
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
        flush_disk_cache_async(&cache, key, coordinator, false);
    }
    #[cfg(not(any(target_os = "android", target_os = "linux")))]
    let _ = device;
}