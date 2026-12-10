//! Per-device persistent Vulkan `wgpu::PipelineCache` leases, lazy reopen, and async flush/release.

#[cfg(any(target_os = "android", target_os = "linux"))]
use std::sync::{Arc, atomic::Ordering};

#[cfg(any(target_os = "android", target_os = "linux"))]
use super::super::vulkan_cache::{DeviceDiskCache, FlushPlan, LeaseDropAction, SaveCoordinator};
#[cfg(any(target_os = "android", target_os = "linux"))]
use super::{DevicePipelineCache, WeakCache, for_device};

/// Scoped borrow of the device's live Vulkan `wgpu::PipelineCache` held across pipeline
/// compilation. While any lease is active, post-flush and idle handle release waits until the
/// compilation finishes and records its dirty mark so no newly compiled pipeline is lost.
#[cfg(any(target_os = "android", target_os = "linux"))]
pub(crate) struct PipelineCacheLease {
    cache: wgpu::PipelineCache,
    coordinator: Arc<SaveCoordinator>,
    device_cache: WeakCache,
}

#[cfg(any(target_os = "android", target_os = "linux"))]
impl std::ops::Deref for PipelineCacheLease {
    type Target = wgpu::PipelineCache;

    fn deref(&self) -> &Self::Target {
        &self.cache
    }
}

#[cfg(any(target_os = "android", target_os = "linux"))]
impl Drop for PipelineCacheLease {
    fn drop(&mut self) {
        match self.coordinator.release_lease() {
            LeaseDropAction::None => {}
            LeaseDropAction::DropNow => {
                if let Some(device_cache) = self.device_cache.upgrade() {
                    device_cache.try_drop_idle_pipeline_cache();
                }
            }
            LeaseDropAction::FlushAsync => {
                if let Some(device_cache) = self.device_cache.upgrade() {
                    device_cache.flush_or_release_pipeline_cache(true);
                }
            }
        }
    }
}

#[cfg(not(any(target_os = "android", target_os = "linux")))]
pub(crate) struct PipelineCacheLease(std::convert::Infallible);

#[cfg(not(any(target_os = "android", target_os = "linux")))]
impl std::ops::Deref for PipelineCacheLease {
    type Target = wgpu::PipelineCache;

    fn deref(&self) -> &Self::Target {
        match self.0 {}
    }
}

#[cfg(any(target_os = "android", target_os = "linux"))]
impl DevicePipelineCache {
    /// Drops the live `wgpu::PipelineCache` handle outside locks if a deferred idle release is
    /// now claimable (no in-flight save, no active compile leases, no unsaved compilations).
    pub(crate) fn try_drop_idle_pipeline_cache(&self) {
        let dropped = self
            .write(|s| {
                let dc = s.disk_cache.as_mut()?;
                let taken = dc.take_if_idle()?;
                self.disk_cache_active.store(false, Ordering::Release);
                Some(taken)
            })
            .flatten();
        drop(dropped);
    }

    /// Reopens the released `wgpu::PipelineCache` handle from disk outside locks and installs it
    /// into `store.disk_cache`, returning `(handle, coordinator)` for either a scoped compile
    /// lease (`lease == true`) or a detached borrow (`lease == false`).
    fn reopen_pipeline_cache(
        &self,
        device: &wgpu::Device,
        key: [u8; 32],
        coordinator: Arc<SaveCoordinator>,
        lease: bool,
    ) -> Option<(wgpu::PipelineCache, Arc<SaveCoordinator>)> {
        if self.is_evicted() || coordinator.is_shutdown() {
            return None;
        }
        let (fresh, loaded_hash) = DeviceDiskCache::reopen_handle(device, &key)?;
        let mut fresh = Some(fresh);
        let mut displaced: Option<wgpu::PipelineCache> = None;
        let result = self
            .write(|s| {
                let dc = s.disk_cache.as_mut()?;
                if dc.coordinator().is_shutdown() {
                    return None;
                }
                let handle = fresh.take()?;
                let (chosen, extra, coord) = dc.install_reopened(handle, loaded_hash, lease);
                displaced = extra;
                self.disk_cache_active.store(true, Ordering::Release);
                Some((chosen, coord))
            })
            .flatten();
        drop((displaced, fresh));
        result
    }

    /// Flushes newly compiled pipelines asynchronously and, when `release` is `true`, drops the
    /// live `wgpu::PipelineCache` handle once idle (immediately outside locks if already clean
    /// and unleased, or on the save worker / final lease drop once pending work drains).
    pub(crate) fn flush_or_release_pipeline_cache(self: &Arc<Self>, release: bool) {
        if !self.disk_cache_active.load(Ordering::Acquire) {
            return;
        }
        let plan = self.write(|s| {
            let Some(dc) = s.disk_cache.as_mut() else {
                self.disk_cache_active.store(false, Ordering::Release);
                return FlushPlan::None;
            };
            let plan = dc.request_flush_or_release(release);
            if matches!(plan, FlushPlan::DropNow(_)) {
                self.disk_cache_active.store(false, Ordering::Release);
            }
            plan
        });
        let Some(plan) = plan else { return };
        match plan {
            FlushPlan::None => {}
            FlushPlan::DropNow(dropped) => drop(dropped),
            FlushPlan::FlushAsync { key, coordinator } => {
                let weak_snap = Arc::downgrade(self);
                let weak_idle = Arc::downgrade(self);
                DeviceDiskCache::flush_async(
                    key,
                    coordinator,
                    move || {
                        let strong = weak_snap.upgrade()?;
                        if strong.is_evicted() {
                            return None;
                        }
                        let pc = strong
                            .read(|store| {
                                store.disk_cache.as_ref().and_then(DeviceDiskCache::try_borrow_detached)
                            })
                            .flatten()?;
                        drop(strong);
                        pc.get_data()
                    },
                    move || {
                        if let Some(strong) = weak_idle.upgrade()
                            && !strong.is_evicted()
                        {
                            strong.try_drop_idle_pipeline_cache();
                        }
                    },
                );
            }
        }
    }
}

/// Acquires a scoped compile lease for `device`'s persistent Vulkan `wgpu::PipelineCache`,
/// lazily reopening it from disk if it was previously released after flushing or at rest.
pub(crate) fn acquire_pipeline_cache(device: &wgpu::Device) -> Option<PipelineCacheLease> {
    #[cfg(any(target_os = "android", target_os = "linux"))]
    {
        let cache = for_device(device)?;
        enum Lookup {
            Live(wgpu::PipelineCache, Arc<SaveCoordinator>),
            Reopen([u8; 32], Arc<SaveCoordinator>),
            Absent,
        }
        let lookup = cache.read(|s| match &s.disk_cache {
            None => Lookup::Absent,
            Some(dc) => match dc.try_borrow_for_lease() {
                Some((pc, coord)) => Lookup::Live(pc, coord),
                None => Lookup::Reopen(dc.key(), dc.coordinator()),
            },
        })?;
        let (pc, coordinator) = match lookup {
            Lookup::Live(pc, coord) => (pc, coord),
            Lookup::Reopen(key, coord) => cache.reopen_pipeline_cache(device, key, coord, true)?,
            Lookup::Absent => return None,
        };
        Some(PipelineCacheLease {
            cache: pc,
            coordinator,
            device_cache: Arc::downgrade(&cache),
        })
    }
    #[cfg(not(any(target_os = "android", target_os = "linux")))]
    {
        let _ = device;
        None
    }
}

/// Returns the device's Vulkan `wgpu::PipelineCache` handle on Android and Linux desktop (lazily
/// reopening from disk if previously released after flushing/idle), or `None` elsewhere or when
/// `PIPELINE_CACHE` is unavailable.
pub(crate) fn wgpu_pipeline_cache(device: &wgpu::Device) -> Option<wgpu::PipelineCache> {
    #[cfg(any(target_os = "android", target_os = "linux"))]
    {
        let cache = for_device(device)?;
        enum Lookup {
            Live(wgpu::PipelineCache),
            Reopen([u8; 32], Arc<SaveCoordinator>),
            Absent,
        }
        let lookup = cache.read(|s| match &s.disk_cache {
            None => Lookup::Absent,
            Some(dc) => match dc.try_borrow_detached() {
                Some(pc) => Lookup::Live(pc),
                None => Lookup::Reopen(dc.key(), dc.coordinator()),
            },
        })?;
        match lookup {
            Lookup::Live(pc) => Some(pc),
            Lookup::Reopen(key, coord) => {
                cache.reopen_pipeline_cache(device, key, coord, false).map(|(pc, _)| pc)
            }
            Lookup::Absent => None,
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
/// pipelines have been compiled since the last save, keeping the live handle open for subsequent
/// startup compilations.
pub(crate) fn flush_pipeline_cache_async(device: &wgpu::Device) {
    #[cfg(any(target_os = "android", target_os = "linux"))]
    if let Some(cache) = for_device(device) {
        cache.flush_or_release_pipeline_cache(false);
    }
    #[cfg(not(any(target_os = "android", target_os = "linux")))]
    let _ = device;
}

/// Flushes any newly compiled pipelines asynchronously and releases `device`'s live Vulkan
/// `wgpu::PipelineCache` handle once idle so the driver can reclaim its backing mapping.
pub(crate) fn flush_and_release_pipeline_cache_async(device: &wgpu::Device) {
    #[cfg(any(target_os = "android", target_os = "linux"))]
    if let Some(cache) = for_device(device) {
        cache.flush_or_release_pipeline_cache(true);
    }
    #[cfg(not(any(target_os = "android", target_os = "linux")))]
    let _ = device;
}