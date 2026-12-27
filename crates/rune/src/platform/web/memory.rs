//! Single-threaded web island memory inspection and `wasm32` GPU residency publication.
//!
//! Keeps a main-thread registry of live primary apps and sibling islands so
//! [`crate::AppHandle::memory`] and [`crate::IslandHandle::memory`] sample live GPU, surface, and
//! CPU runtime footprints synchronously on demand (zero per-frame cost when uncalled), while
//! falling back cleanly to the last published snapshot if called re-entrantly mid-frame.

use crate::platform::web::app::WebAppExt as _;
use std::cell::RefCell;
#[cfg(feature = "memory-inspect")]
use std::collections::HashMap;
use std::rc::Weak;

use rune_window::window::Window;

use crate::app::IslandMemory;
#[cfg(feature = "memory-inspect")]
use crate::app::{IslandMemorySharing, SurfaceConfigSummary};

use super::Running;

#[cfg(feature = "memory-inspect")]
struct MemoryEntry {
    running: Weak<RefCell<Option<Running>>>,
    include_shared: bool,
    ever_inspected: bool,
    last_published: Option<IslandMemory>,
}

#[cfg(feature = "memory-inspect")]
#[derive(Default)]
struct MemoryRegistry {
    primary: HashMap<u64, MemoryEntry>,
    islands: HashMap<u64, MemoryEntry>,
}

#[cfg(feature = "memory-inspect")]
thread_local! {
    static MEMORY_REGISTRY: RefCell<MemoryRegistry> = RefCell::default();
}

/// RAII guard unregistering a [`Running`] canvas from [`MEMORY_REGISTRY`] on close or teardown.
#[cfg(feature = "memory-inspect")]
pub(super) struct Registration {
    primary_id: Option<u64>,
    island_id: Option<u64>,
}

#[cfg(not(feature = "memory-inspect"))]
pub(super) struct Registration;

#[cfg(not(feature = "memory-inspect"))]
impl Registration {
    #[inline(always)]
    pub(super) fn register(
        _primary_id: Option<u64>,
        _island_id: Option<u64>,
        _running: Weak<RefCell<Option<Running>>>,
    ) -> Self {
        Self
    }
}

#[cfg(feature = "memory-inspect")]
impl Registration {
    pub(super) fn register(
        primary_id: Option<u64>,
        island_id: Option<u64>,
        running: Weak<RefCell<Option<Running>>>,
    ) -> Self {
        let _ = MEMORY_REGISTRY.try_with(|cell| {
            if let Ok(mut reg) = cell.try_borrow_mut() {
                if let Some(pid) = primary_id {
                    reg.primary.insert(
                        pid,
                        MemoryEntry {
                            running: Weak::clone(&running),
                            include_shared: true,
                            ever_inspected: false,
                            last_published: None,
                        },
                    );
                }
                if let Some(iid) = island_id {
                    reg.islands.insert(
                        iid,
                        MemoryEntry {
                            running,
                            include_shared: false,
                            ever_inspected: false,
                            last_published: None,
                        },
                    );
                }
            }
        });
        Self {
            primary_id,
            island_id,
        }
    }
}

#[cfg(feature = "memory-inspect")]
impl Drop for Registration {
    fn drop(&mut self) {
        let _ = MEMORY_REGISTRY.try_with(|cell| {
            if let Ok(mut reg) = cell.try_borrow_mut() {
                if let Some(pid) = self.primary_id {
                    reg.primary.remove(&pid);
                }
                if let Some(iid) = self.island_id {
                    reg.islands.remove(&iid);
                }
            }
        });
    }
}

/// Drops all live memory-inspection registrations on page exit or fatal shutdown.
pub(super) fn clear_all() {
    #[cfg(feature = "memory-inspect")]
    let _ = MEMORY_REGISTRY.try_with(|cell| {
        if let Ok(mut reg) = cell.try_borrow_mut() {
            reg.primary.clear();
            reg.islands.clear();
        }
    });
}

#[cfg(feature = "memory-inspect")]
fn sample_entry(primary: bool, id: u64) -> Option<IslandMemory> {
    let (weak, include_shared, fallback) = MEMORY_REGISTRY
        .try_with(|cell| {
            let mut reg = cell.try_borrow_mut().ok()?;
            let map = if primary {
                &mut reg.primary
            } else {
                &mut reg.islands
            };
            let entry = map.get_mut(&id)?;
            entry.ever_inspected = true;
            Some((
                Weak::clone(&entry.running),
                entry.include_shared,
                entry.last_published,
            ))
        })
        .ok()??;
    let rc = weak.upgrade()?;
    let _web_turn = rune_window::platform::web::enter_web_external_turn();
    let Ok(mut guard) = rc.try_borrow_mut() else {
        return fallback;
    };
    let r = guard.as_mut()?;
    let sampled = r.sample_memory(include_shared);
    drop(guard);
    let _ = MEMORY_REGISTRY.try_with(|cell| {
        if let Ok(mut reg) = cell.try_borrow_mut() {
            let map = if primary {
                &mut reg.primary
            } else {
                &mut reg.islands
            };
            if let Some(entry) = map.get_mut(&id) {
                entry.last_published = Some(sampled);
            }
        }
    });
    Some(sampled)
}

/// Samples the primary web canvas backing `shared_id` (`AppHandle::memory`).
pub(crate) fn sample_primary_memory(shared_id: u64) -> Option<IslandMemory> {
    #[cfg(feature = "memory-inspect")]
    { sample_entry(true, shared_id) }
    #[cfg(not(feature = "memory-inspect"))]
    { let _ = shared_id; None }
}

/// Samples the sibling web island backing `island_id` (`IslandHandle::memory`).
pub(crate) fn sample_island_memory(island_id: u64) -> Option<IslandMemory> {
    #[cfg(feature = "memory-inspect")]
    { sample_entry(false, island_id) }
    #[cfg(not(feature = "memory-inspect"))]
    { let _ = island_id; None }
}

impl Running {
    /// Returns the active GPU side only while its device has not been lost.
    #[inline]
    fn live_gpu(&self) -> Option<&super::gpu::GpuSide> {
        if self.gpu_device_lost {
            return None;
        }
        self.draw.gpu().filter(|side| !side.gpu.is_lost())
    }

    #[cfg(not(feature = "memory-inspect"))]
    #[inline(always)]
    fn has_memory_inspector(&self) -> bool {
        false
    }

    #[cfg(feature = "memory-inspect")]
    fn has_memory_inspector(&self) -> bool {
        let primary_id = self._memory.primary_id;
        let island_id = self._memory.island_id;
        if primary_id.is_none() && island_id.is_none() {
            return false;
        }
        MEMORY_REGISTRY
            .try_with(|cell| {
                let Ok(reg) = cell.try_borrow() else {
                    return false;
                };
                primary_id
                    .is_some_and(|pid| reg.primary.get(&pid).is_some_and(|e| e.ever_inspected))
                    || island_id
                        .is_some_and(|iid| reg.islands.get(&iid).is_some_and(|e| e.ever_inspected))
            })
            .unwrap_or(false)
    }

    /// Samples this web canvas's live GPU, surface, CPU runtime, and sharing footprint.
    #[cfg(feature = "memory-inspect")]
    pub(super) fn sample_memory(&mut self, include_shared: bool) -> IslandMemory {
        let (gpu, configured_surface, device_shared) = match self.live_gpu() {
            Some(side) => {
                let wid = self.app.rt().residency_window_id();
                let usage = side.renderer.gpu_resource_usage_for(wid);
                let surface = (!super::gpu::is_unconfigured(side))
                    .then(|| SurfaceConfigSummary::from_config(&side.config));
                (Some(usage), surface, self.shares_gpu_device)
            }
            None => (None, None, false),
        };
        let (runtime, fonts_shared, shared_font_bytes) = self.app.rt_mut().memory_estimate();
        let sharing = IslandMemorySharing {
            device: device_shared,
            fonts: fonts_shared,
            surface: false,
        };
        IslandMemory::compose(
            gpu,
            configured_surface,
            runtime,
            sharing,
            shared_font_bytes,
            include_shared,
        )
    }

    #[cfg(not(feature = "memory-inspect"))]
    #[inline(always)]
    fn update_cached_memory_snapshot(&mut self) {}

    #[cfg(feature = "memory-inspect")]
    fn update_cached_memory_snapshot(&mut self) {
        let primary_id = self._memory.primary_id;
        let island_id = self._memory.island_id;
        if primary_id.is_none() && island_id.is_none() {
            return;
        }
        let sampled = self.sample_memory(primary_id.is_some());
        let _ = MEMORY_REGISTRY.try_with(|cell| {
            if let Ok(mut reg) = cell.try_borrow_mut() {
                if let Some(pid) = primary_id
                    && let Some(entry) = reg.primary.get_mut(&pid)
                {
                    entry.last_published = Some(sampled);
                }
                if let Some(iid) = island_id
                    && let Some(entry) = reg.islands.get_mut(&iid)
                {
                    let mut sibling = sampled;
                    sibling.shared = None;
                    entry.last_published = Some(sibling);
                }
            }
        });
    }

    #[cfg(not(feature = "memory-inspect"))]
    #[inline(always)]
    fn clear_cached_memory_gpu(&self) {}

    #[cfg(feature = "memory-inspect")]
    fn clear_cached_memory_gpu(&self) {
        let primary_id = self._memory.primary_id;
        let island_id = self._memory.island_id;
        let _ = MEMORY_REGISTRY.try_with(|cell| {
            if let Ok(mut reg) = cell.try_borrow_mut() {
                if let Some(pid) = primary_id
                    && let Some(entry) = reg.primary.get_mut(&pid)
                    && let Some(mem) = &mut entry.last_published
                {
                    mem.clear_gpu();
                }
                if let Some(iid) = island_id
                    && let Some(entry) = reg.islands.get_mut(&iid)
                    && let Some(mem) = &mut entry.last_published
                {
                    mem.clear_gpu();
                }
            }
        });
    }

    /// Opt-in per-frame GPU/CPU residency publication matching native's `set_residency_tracking`
    /// cadence: a single relaxed atomic load when tracking is off (zero per-frame cost).
    pub(in crate::platform::web) fn publish_frame_gpu_snapshots_if_enabled(&mut self) {
        if !crate::render::residency_tracking_enabled() {
            return;
        }
        let published = if let Some(side) = self.live_gpu() {
            let rt = self.app.rt();
            let wid = rt.residency_window_id();
            if let Some(sample) = crate::render::residency::publish_frame_residency_if_enabled(
                &side.renderer,
                wid,
                &rt.text.atlas,
                &rt.images,
                self.window_handle.residency_detail(),
            ) {
                let usage = side.renderer.gpu_resource_usage_for(wid);
                rt.set_gpu_residency(Some(sample.residency()));
                rt.set_gpu_resource_usage(Some(usage));
                self.window_handle
                    .sync_gpu_snapshots(Some(sample), Some(usage));
                true
            } else {
                false
            }
        } else {
            false
        };
        if published && self.has_memory_inspector() {
            self.update_cached_memory_snapshot();
        }
    }

    /// Refreshes GPU and CPU snapshots on rest, active trim, and cold trim only when residency
    /// tracking or memory inspection has been opted into (zero cost when uncalled).
    pub(in crate::platform::web) fn publish_gpu_snapshots(&mut self) {
        let track_residency = crate::render::residency_tracking_enabled()
            || self.app.rt().gpu_resource_usage().is_some()
            || self.window_handle.residency().is_some();
        let inspect_memory = self.has_memory_inspector();
        if !track_residency && !inspect_memory {
            return;
        }
        if track_residency {
            if let Some(side) = self.live_gpu() {
                let rt = self.app.rt();
                let wid = rt.residency_window_id();
                let sample = side.renderer.residency_sample(
                    wid,
                    Some(&rt.text.atlas),
                    Some(&rt.images),
                    self.window_handle.residency_detail(),
                );
                let usage = side.renderer.gpu_resource_usage_for(wid);
                rt.set_gpu_residency(Some(sample.residency()));
                rt.set_gpu_resource_usage(Some(usage));
                self.window_handle
                    .sync_gpu_snapshots(Some(sample), Some(usage));
                crate::render::residency::publish_window_residency(sample.residency());
            } else {
                let rt = self.app.rt();
                rt.set_gpu_residency(None);
                rt.set_gpu_resource_usage(None);
                self.window_handle.sync_runtime_residency(rt, None);
            }
        }
        if inspect_memory {
            self.update_cached_memory_snapshot();
        }
    }

    /// Marks this canvas's GPU device lost so no later sample or trim republishes stale GPU bytes,
    /// then clears all cached GPU residency and surface snapshots.
    pub(in crate::platform::web) fn mark_gpu_device_lost(&mut self, lost_epoch: Option<u64>) {
        self.gpu_device_lost = true;
        self.shares_gpu_device = false;
        self.idle_surface_config = super::web_math::idle_surface::WebIdleSurfaceConfig::DISABLED;
        self.reset_idle_surface();
        self.clear_gpu_residency(lost_epoch);
    }

    /// Clears cached GPU residency snapshots on GPU loss, CPU fallback, or canvas teardown.
    pub(in crate::platform::web) fn clear_gpu_residency(&self, lost_epoch: Option<u64>) {
        let rt = self.app.rt();
        let wid = rt.residency_window_id();
        rt.set_gpu_residency(None);
        rt.set_gpu_resource_usage(None);
        self.window_handle.sync_gpu_snapshots(None, None);
        crate::render::residency::remove_window_residency(wid);
        if let Some(epoch) = lost_epoch {
            crate::render::residency::purge_lost_device_epoch(epoch);
        }
        self.clear_cached_memory_gpu();
    }

    /// Applies queued [`crate::Tx::release_damage_copy`] requests and fulfills on-demand
    /// [`crate::Tx::read_gpu_resources`] callbacks against this canvas's live GPU renderer.
    pub(in crate::platform::web) fn apply_gpu_resource_requests(&mut self, window: &Window) {
        if self.app.rt().take_release_damage_copy()
            && !self.gpu_device_lost
            && let Some(side) = self.draw.gpu_mut()
            && !side.gpu.is_lost()
        {
            side.renderer.release_damage_copy();
        }
        if !self.app.rt().has_pending_gpu_resource_reads() {
            return;
        }
        let wid = self.app.rt().residency_window_id();
        let usage = self
            .live_gpu()
            .map(|side| side.renderer.gpu_resource_usage_for(wid));
        self.app.rt().set_gpu_resource_usage(usage);
        self.window_handle.set_gpu_resource_usage(usage);
        if self.app.deliver_gpu_resource_reads(usage) {
            self.frame_touch.mark_full();
            self.last_presented = None;
            self.request_redraw(window);
        }
    }
}
