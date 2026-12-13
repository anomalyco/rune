//! Single-threaded web island memory inspection and `wasm32` GPU residency publication.
//!
//! Keeps a main-thread registry of live primary apps and sibling islands so
//! [`crate::AppHandle::memory`] and [`crate::IslandHandle::memory`] sample live GPU, surface, and
//! CPU runtime footprints synchronously on demand (zero per-frame cost when uncalled), while
//! falling back cleanly to the last published snapshot if called re-entrantly mid-frame.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Weak;

use winit::window::Window;

use crate::app::{IslandMemory, IslandMemorySharing, SurfaceConfigSummary};

use super::Running;

struct MemoryEntry {
    running: Weak<RefCell<Option<Running>>>,
    include_shared: bool,
    last_published: Option<IslandMemory>,
}

#[derive(Default)]
struct MemoryRegistry {
    primary: HashMap<u64, MemoryEntry>,
    islands: HashMap<u64, MemoryEntry>,
}

thread_local! {
    static MEMORY_REGISTRY: RefCell<MemoryRegistry> = RefCell::default();
}

/// RAII guard unregistering a [`Running`] canvas from [`MEMORY_REGISTRY`] on close or teardown.
pub(super) struct Registration {
    primary_id: Option<u64>,
    island_id: Option<u64>,
}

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
    let _ = MEMORY_REGISTRY.try_with(|cell| {
        if let Ok(mut reg) = cell.try_borrow_mut() {
            reg.primary.clear();
            reg.islands.clear();
        }
    });
}

fn sample_entry(primary: bool, id: u64) -> Option<IslandMemory> {
    let (weak, include_shared, fallback) = MEMORY_REGISTRY
        .try_with(|cell| {
            let reg = cell.borrow();
            let map = if primary { &reg.primary } else { &reg.islands };
            map.get(&id)
                .map(|e| (Weak::clone(&e.running), e.include_shared, e.last_published))
        })
        .ok()??;
    let rc = weak.upgrade()?;
    let Ok(mut guard) = rc.try_borrow_mut() else {
        return fallback;
    };
    let r = guard.as_mut()?;
    let sampled = r.sample_memory(include_shared);
    drop(guard);
    let _ = MEMORY_REGISTRY.try_with(|cell| {
        if let Ok(mut reg) = cell.try_borrow_mut() {
            let map = if primary { &mut reg.primary } else { &mut reg.islands };
            if let Some(entry) = map.get_mut(&id) {
                entry.last_published = Some(sampled);
            }
        }
    });
    Some(sampled)
}

/// Samples the primary web canvas backing `shared_id` (`AppHandle::memory`).
pub(crate) fn sample_primary_memory(shared_id: u64) -> Option<IslandMemory> {
    sample_entry(true, shared_id)
}

/// Samples the sibling web island backing `island_id` (`IslandHandle::memory`).
pub(crate) fn sample_island_memory(island_id: u64) -> Option<IslandMemory> {
    sample_entry(false, island_id)
}

impl Running {
    /// Samples this web canvas's live GPU, surface, CPU runtime, and sharing footprint.
    pub(super) fn sample_memory(&mut self, include_shared: bool) -> IslandMemory {
        let (gpu, configured_surface, device_shared) = match self.draw.gpu() {
            Some(side) => {
                let wid = self.app.rt().residency_window_id();
                let usage = side.renderer.gpu_resource_usage_for(wid);
                let surface = (!super::gpu::is_unconfigured(side))
                    .then(|| SurfaceConfigSummary::from_config(&side.config));
                let device_shared =
                    side.backend == wgpu::Backend::BrowserWebGpu && !self.owns_gpu_device;
                (Some(usage), surface, device_shared)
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
        let published = if let Some(side) = self.draw.gpu() {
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
        if published {
            self.update_cached_memory_snapshot();
        }
    }

    /// Publishes fresh GPU and CPU residency snapshots on rest, active trim, and cold trim.
    pub(in crate::platform::web) fn publish_gpu_snapshots(&mut self) {
        if let Some(side) = self.draw.gpu() {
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
            self.window_handle
                .sync_runtime_residency(self.app.rt(), None);
        }
        self.update_cached_memory_snapshot();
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
            && let Some(side) = self.draw.gpu_mut()
        {
            side.renderer.release_damage_copy();
        }
        if !self.app.rt().has_pending_gpu_resource_reads() {
            return;
        }
        let wid = self.app.rt().residency_window_id();
        let usage = self
            .draw
            .gpu()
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