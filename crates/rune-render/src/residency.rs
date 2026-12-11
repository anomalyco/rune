//! Per-window and per-owner CPU/GPU resource residency ledger.
//!
//! Tracks exact logical backing bytes (`Σmip max(1, w >> i) * max(1, h >> i) * layers * bpp` for
//! 2D textures and atlases; `wgpu::Buffer::size()` for vertex, uniform, and staging rings) split
//! into `allocated_bytes`, `used_bytes`, `pinned_bytes`, `evictable_bytes`, and `in_flight_bytes`
//! across every Rune owner, keyed by `(device_epoch, window_id)`.
//!
//! GPU texture and buffer figures are **logical** device bytes (`MemoryDomain::GpuLogical`),
//! distinct from OS `Private WS`, `RssAnon`, `phys_footprint`, and Rust `heapLive`. Never sum
//! `MemoryDomain::GpuLogical` into `heapLive` or subtract it from `procwatch::Snapshot::unaccounted()`.

use std::fmt::Write as _;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};

use rune_image::pixels::ImageAtlas;
use rune_text::Atlas;
use rustc_hash::FxHashMap;

mod accounting;
pub mod gpu_resources;
pub mod layer_pools;

pub use accounting::{
    LedgerSummary, MemoryDomain, OwnerResidency, ResourceOwner, SharedAllocation, SharedHandleKey,
    WindowResidency, mip_chain_bytes, texture_logical_bytes,
};
pub use gpu_resources::{GpuResourceBytes, GpuResourceClass, GpuResourceKind, GpuResourceUsage};
pub use layer_pools::{
    LayerSurfaceClass, LayerSurfacePools, LayerTally, ResidencyDetail, ResidencySample,
};

use super::{Renderer, variant};

struct SharedEntry {
    residency: OwnerResidency,
    windows: Vec<u64>,
}

/// Multi-window CPU/GPU residency ledger with shared-handle deduplication and device-epoch safety.
///
/// Keys are trusted internal window ids and handle ids, so the maps use Fx hashing; every
/// aggregate is an order-independent sum or max, so iteration order never changes a result.
#[derive(Default)]
pub struct ResidencyLedger {
    windows: FxHashMap<u64, WindowResidency>,
    shared: FxHashMap<SharedHandleKey, SharedEntry>,
}

impl ResidencyLedger {
    /// Creates an empty ledger.
    pub fn new() -> Self {
        Self::default()
    }

    /// Records or replaces the exclusive residency snapshot for `snapshot.window_id`.
    pub fn record_window(&mut self, snapshot: WindowResidency) {
        self.windows.insert(snapshot.window_id, snapshot);
    }

    /// Registers or updates a shared handle referenced by `window_id` without double-counting.
    pub fn record_shared(&mut self, window_id: u64, allocation: SharedAllocation) {
        let entry = self
            .shared
            .entry(allocation.key)
            .or_insert_with(|| SharedEntry {
                residency: allocation.residency,
                windows: Vec::new(),
            });
        entry.residency = allocation.residency;
        if !entry.windows.contains(&window_id) {
            entry.windows.push(window_id);
        }
    }

    /// Detaches `window_id` from a shared handle, dropping the entry when no co-owner remains.
    pub fn release_shared(&mut self, window_id: u64, key: SharedHandleKey) {
        // One probe: detach through the occupied entry and remove it in place when it empties.
        if let std::collections::hash_map::Entry::Occupied(mut slot) = self.shared.entry(key) {
            slot.get_mut().windows.retain(|&id| id != window_id);
            if slot.get().windows.is_empty() {
                slot.remove();
            }
        }
    }

    /// Removes a closed window's exclusive snapshot and detaches it from every shared handle.
    pub fn remove_window(&mut self, window_id: u64) {
        self.windows.remove(&window_id);
        self.shared.retain(|_, e| {
            e.windows.retain(|&id| id != window_id);
            !e.windows.is_empty()
        });
    }

    fn retain_epochs(&mut self, keep: impl Fn(u64) -> bool) -> usize {
        let before = self.windows.len() + self.shared.len();
        self.windows.retain(|_, w| keep(w.device_epoch));
        self.shared.retain(|k, _| keep(k.device_epoch));
        before.saturating_sub(self.windows.len() + self.shared.len())
    }

    /// Drops every entry whose `device_epoch < new_epoch` (WebGPU/DX12 device-loss safety).
    pub fn advance_device_epoch(&mut self, new_epoch: u64) -> usize {
        self.retain_epochs(|e| e >= new_epoch)
    }

    /// Drops every entry belonging to `lost_epoch`. Returns removed count.
    pub fn purge_device_epoch(&mut self, lost_epoch: u64) -> usize {
        self.retain_epochs(|e| e != lost_epoch)
    }

    /// Returns the last recorded exclusive snapshot for `window_id`.
    pub fn window(&self, window_id: u64) -> Option<WindowResidency> {
        self.windows.get(&window_id).copied()
    }

    /// Aggregates every live window and deduplicated shared handle currently in the ledger.
    pub fn aggregate(&self) -> LedgerSummary {
        self.aggregate_filtered(None)
    }

    /// Aggregates only live windows and deduplicated shared handles matching `device_epoch`.
    pub fn aggregate_for_epoch(&self, device_epoch: u64) -> LedgerSummary {
        self.aggregate_filtered(Some(device_epoch))
    }

    fn aggregate_filtered(&self, only_epoch: Option<u64>) -> LedgerSummary {
        let mut out = LedgerSummary::default();
        let bump = |cur: &mut Option<u64>, e: u64| *cur = Some(cur.map_or(e, |c| c.max(e)));
        for w in self.windows.values() {
            if only_epoch.is_some_and(|e| w.device_epoch != e) {
                continue;
            }
            out.window_count += 1;
            bump(&mut out.device_epoch, w.device_epoch);
            for o in ResourceOwner::ALL {
                out.owners[o.index()].add_assign(w.owners[o.index()]);
            }
        }
        for (key, entry) in &self.shared {
            if only_epoch.is_some_and(|e| key.device_epoch != e) {
                continue;
            }
            out.shared_handle_count += 1;
            bump(&mut out.device_epoch, key.device_epoch);
            out.owners[key.owner.index()].add_assign(entry.residency);
        }
        for o in ResourceOwner::ALL {
            match o.domain() {
                MemoryDomain::GpuLogical => out.gpu_logical.add_assign(out.owners[o.index()]),
                MemoryDomain::CpuHeap => out.cpu_heap.add_assign(out.owners[o.index()]),
            }
        }
        out
    }

    /// Formats a human-readable summary for `procwatch::alloc::sites` dumps.
    pub fn format_pool_report(&self) -> String {
        let agg = self.aggregate();
        let mut out = String::with_capacity(512);
        let (g, c) = (agg.gpu_logical, agg.cpu_heap);
        writeln!(
            out,
            "ledger windows={} shared={} epoch={} gpu_logical_alloc={} gpu_logical_evictable={} cpu_heap_alloc={} cpu_heap_evictable={}",
            agg.window_count,
            agg.shared_handle_count,
            agg.device_epoch.unwrap_or(0),
            g.allocated_bytes,
            g.evictable_bytes,
            c.allocated_bytes,
            c.evictable_bytes,
        ).ok();
        for o in ResourceOwner::ALL {
            write_owner_line(&mut out, "owner=", o, agg.owner(o));
        }
        out
    }
}

static RESIDENCY_TRACKING: AtomicBool = AtomicBool::new(false);

/// Enables or disables opt-in per-frame GPU/CPU residency publishing (`false` by default).
/// When off, drawn frames take a single relaxed atomic load with zero mutexes and zero pool walks.
pub fn set_residency_tracking(enabled: bool) {
    RESIDENCY_TRACKING.store(enabled, Ordering::Relaxed);
}

/// Whether per-frame residency publishing is currently enabled.
#[inline]
pub fn residency_tracking_enabled() -> bool {
    RESIDENCY_TRACKING.load(Ordering::Relaxed)
}

fn with_ledger<R>(f: impl FnOnce(&mut ResidencyLedger) -> R) -> R {
    static LEDGER: OnceLock<Mutex<ResidencyLedger>> = OnceLock::new();
    let lock = LEDGER.get_or_init(|| Mutex::new(ResidencyLedger::new()));
    f(&mut lock.lock().unwrap_or_else(|e| e.into_inner()))
}

/// Process-wide aggregated residency snapshot across all live windows (demand-driven, no threads).
pub fn residency_ledger_snapshot() -> LedgerSummary {
    with_ledger(|l| l.aggregate())
}

/// Returns the latest published residency snapshot for `window_id`, if present.
pub fn window_residency_snapshot(window_id: u64) -> Option<WindowResidency> {
    with_ledger(|l| l.window(window_id))
}

#[cfg(not(target_arch = "wasm32"))]
pub fn publish_window_residency(snapshot: WindowResidency) {
    with_ledger(|l| l.record_window(snapshot));
}

#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)]
pub fn publish_core_frame_residency_if_enabled(
    renderer: &Renderer,
    window_id: u64,
    atlas: &Atlas,
    images: &ImageAtlas,
    detail: ResidencyDetail,
) -> Option<ResidencySample> {
    if !residency_tracking_enabled() {
        return None;
    }
    let sample = renderer.residency_sample(window_id, Some(atlas), Some(images), detail);
    publish_window_residency(sample.residency());
    Some(sample)
}

#[cfg(not(target_arch = "wasm32"))]
pub fn remove_window_residency(window_id: u64) {
    with_ledger(|l| l.remove_window(window_id));
}

#[cfg(not(target_arch = "wasm32"))]
pub fn purge_lost_device_epoch(lost_epoch: u64) {
    with_ledger(|l| {
        let _ = l.purge_device_epoch(lost_epoch);
    });
}

fn set_cpu_atlas(dst: &mut OwnerResidency, c: rune_text::AtlasCpuResidency) {
    *dst = OwnerResidency::default();
    dst.add_classified(
        c.allocated_bytes,
        c.used_bytes,
        c.pinned_bytes,
        c.evictable_bytes,
        0,
        c.allocations,
    );
}

/// Computes CPU-side glyph atlas residency and overlays it onto an optional cached GPU snapshot.
pub fn runtime_cpu_residency(
    atlas: &Atlas,
    cached_gpu: Option<WindowResidency>,
) -> WindowResidency {
    let mut snap = cached_gpu.unwrap_or_else(|| WindowResidency::new(0, 0));
    set_cpu_atlas(
        snap.owner_mut(ResourceOwner::CpuGlyphAtlas),
        atlas.cpu_residency(),
    );
    snap
}

fn write_owner_line(out: &mut String, prefix: &str, o: ResourceOwner, r: OwnerResidency) {
    writeln!(
        out,
        "{prefix}{} domain={} alloc={} used={} pinned={} evictable={} in_flight={} count={}",
        o.as_str(),
        o.domain().as_str(),
        r.allocated_bytes,
        r.used_bytes,
        r.pinned_bytes,
        r.evictable_bytes,
        r.in_flight_bytes,
        r.allocations,
    )
    .ok();
}

#[cfg(feature = "media")]
fn add_import(dst: &mut OwnerResidency, r: rune_media::native_surface::ImportResidency) {
    dst.add_classified(
        r.allocated_bytes,
        r.used_bytes,
        r.pinned_bytes,
        r.evictable_bytes,
        r.in_flight_bytes,
        r.allocations,
    );
}

impl Renderer {
    /// Zero-allocation logical residency snapshot for this renderer's GPU resources (`window_id = 0`).
    pub fn residency(&self) -> WindowResidency {
        self.residency_snapshot(0, None, None)
    }

    /// Zero-allocation per-window CPU/GPU residency snapshot across all 8 [`ResourceOwner`]s.
    pub fn residency_snapshot(
        &self,
        window_id: u64,
        atlas: Option<&Atlas>,
        images: Option<&ImageAtlas>,
    ) -> WindowResidency {
        self.residency_snapshot_into(window_id, atlas, images, None)
    }

    fn fill_glyph_residency(&self, snap: &mut WindowResidency, atlas: Option<&Atlas>) {
        let gpu = snap.owner_mut(ResourceOwner::GpuGlyphAtlas);
        let p0_alloc = texture_logical_bytes(&self.atlas);
        let p0_used = atlas.map_or(p0_alloc, |a| {
            u64::from(a.page_used_rows(0).min(self.atlas.height()))
                .saturating_mul(u64::from(self.atlas.width()))
                .min(p0_alloc)
        });
        gpu.add_pinned(p0_alloc, p0_used, 1);

        for (i, (tex, _)) in self.atlas_pages.iter().enumerate() {
            let page_idx = i + 1;
            let alloc = texture_logical_bytes(tex);
            match atlas {
                Some(a) if page_idx >= a.page_count() || a.page_used_rows(page_idx) == 0 => {
                    gpu.add_evictable(alloc, 0, 1);
                }
                Some(a) => {
                    let rows = a.page_used_rows(page_idx).min(tex.height());
                    gpu.add_pinned(
                        alloc,
                        u64::from(rows)
                            .saturating_mul(u64::from(tex.width()))
                            .min(alloc),
                        1,
                    );
                }
                None => gpu.add_pinned(alloc, alloc, 1),
            }
        }
        if let variant::Uber::Windfoil { outlines, .. } = &self.uber {
            let alloc = texture_logical_bytes(outlines);
            let used = atlas.map_or(alloc, |a| {
                (a.outlines.used_len() as u64)
                    .saturating_mul(std::mem::size_of::<[u32; 4]>() as u64)
                    .min(alloc)
            });
            gpu.add_pinned(alloc, used, 1);
        }
        if let Some(a) = atlas {
            set_cpu_atlas(
                snap.owner_mut(ResourceOwner::CpuGlyphAtlas),
                a.cpu_residency(),
            );
        }
    }

    fn fill_image_residency(&self, snap: &mut WindowResidency, images: Option<&ImageAtlas>) {
        let out = snap.owner_mut(ResourceOwner::ImageAtlas);
        let stand_in = texture_logical_bytes(&self.stand_in);
        out.add_pinned(stand_in, stand_in, 1);
        self.for_each_unique_image_texture(|idx, tex| {
            let alloc = texture_logical_bytes(tex);
            match images.and_then(|ia| ia.pages.get(idx)) {
                Some(p) if p.is_active() && p.is_shown() => {
                    let used = if p.block_meta().is_some() || p.standalone_meta().is_some() {
                        alloc
                    } else {
                        p.used_pixel_bytes() as u64
                    };
                    out.add_pinned(alloc, used.min(alloc), 1);
                }
                Some(p) if p.is_active() => {
                    let used = if p.block_meta().is_some() || p.standalone_meta().is_some() {
                        alloc
                    } else {
                        p.used_pixel_bytes() as u64
                    };
                    out.add_evictable(alloc, used.min(alloc), 1);
                }
                Some(_) => out.add_evictable(alloc, 0, 1),
                None if images.is_some() => out.add_evictable(alloc, 0, 1),
                None => out.add_pinned(alloc, alloc, 1),
            }
        });
    }

    fn fill_io_and_buffer_residency(&self, snap: &mut WindowResidency) {
        #[cfg(feature = "media")]
        {
            let ns = snap.owner_mut(ResourceOwner::NativeSurfaceImports);
            if let Some(sr) = &self.surfaces {
                add_import(ns, sr.residency());
            }
            if let Some(imp) = &self.surface_importer {
                add_import(ns, imp.residency());
            }
        }

        let st = self.uploads.staging_residency();
        snap.owner_mut(ResourceOwner::StagingRings).add_classified(
            st.allocated_bytes,
            st.used_bytes,
            st.pinned_bytes,
            st.evictable_bytes,
            st.in_flight_bytes,
            st.allocations,
        );

        let ib = snap.owner_mut(ResourceOwner::InstanceBuffers);
        let inst_alloc = self.instances.buffer().size();
        let inst_used = u64::from(self.count)
            .saturating_mul(std::mem::size_of::<super::Instance>() as u64)
            .min(inst_alloc);
        ib.add_pinned(inst_alloc, inst_used, 1);
        ib.add_pinned(self.globals.size(), self.globals.size(), 1);
        if let Some(cq) = self.clear_quad.get() {
            ib.add_pinned(cq.size(), cq.size(), 1);
        }
        // Compact vertex + style uniform buffers live under `ResourceOwner::InstanceBuffers`
        // alongside `self.globals` and Windfoil fill uniforms (split into `InstanceBuffers` vs
        // `UniformBuffers` in `GpuResourceKind`).
        if let Some(cg) = self.compact_glyphs.active() {
            let (vb_alloc, vb_used, sb_alloc, sb_used) = cg.buffer_residency();
            ib.add_pinned(vb_alloc, vb_used, 1);
            ib.add_pinned(sb_alloc, sb_used, 1);
        }
        if let variant::Uber::Windfoil { fill, .. } = &self.uber {
            let (bytes, allocs) = fill.buffer_residency();
            ib.add_pinned(bytes, bytes, allocs);
        }
        self.add_pose_residency(ib);
    }

    /// Formats a per-owner residency report line block for `procwatch::alloc::sites` dumps.
    #[cfg(all(feature = "alloc-sites", not(target_arch = "wasm32")))]
    pub fn format_residency_pools(&self) -> String {
        let (snap, pools) = self.residency_snapshot_with_layer_pools(0, None, None);
        let g = snap.gpu_logical_totals();
        let mut out = String::with_capacity(512);
        writeln!(
            out,
            "residency epoch={} gpu_logical_alloc={} gpu_logical_used={} gpu_logical_pinned={} gpu_logical_evictable={} gpu_logical_in_flight={}",
            snap.device_epoch,
            g.allocated_bytes,
            g.used_bytes,
            g.pinned_bytes,
            g.evictable_bytes,
            g.in_flight_bytes,
        ).ok();
        for (o, r) in snap.iter() {
            if r.allocated_bytes > 0 || r.allocations > 0 {
                write_owner_line(&mut out, "residency-owner ", o, r);
            }
        }
        pools.write_report(&mut out, "residency-layer-pool ");
        out
    }
}
