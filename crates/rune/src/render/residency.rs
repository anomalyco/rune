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

use std::collections::HashMap;
use std::fmt::Write as _;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};

use crate::pixels::ImageAtlas;
use crate::text::Atlas;

mod gpu_resources;
#[cfg(test)]
#[path = "residency/gpu_resources_tests.rs"]
mod gpu_resources_tests;

pub use gpu_resources::{GpuResourceBytes, GpuResourceClass, GpuResourceKind, GpuResourceUsage};

use super::{Renderer, pass, variant};

/// Memory domain separating logical GPU device resources from Rust CPU heap buffers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MemoryDomain {
    /// Logical GPU texture/buffer footprint (distinct from OS private RSS and Rust `heapLive`).
    GpuLogical,
    /// CPU-side backing buffers allocated on the Rust heap (already inside `heapLive`).
    CpuHeap,
}

impl MemoryDomain {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::GpuLogical => "gpu_logical",
            Self::CpuHeap => "cpu_heap",
        }
    }
}

/// Canonical resource owners tracked by Rune's residency ledger.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum ResourceOwner {
    /// GPU glyph mask atlas pages (`R8Unorm`) and Windfoil GPU outline store (`Rgba32Uint`).
    GpuGlyphAtlas = 0,
    /// CPU glyph mask atlas shadow rows (`R8`) and CPU outline texels (`[u32; 4]`).
    CpuGlyphAtlas = 1,
    /// GPU image atlas shelf/standalone pages and 1×1 stand-in texture.
    ImageAtlas = 2,
    /// Isolated layer targets (live, cached, retained, spare), shader scratches, and damage target.
    LayerSurfaces = 3,
    /// Pooled backdrop copies, dual-mip backdrop-blur pyramids + uniforms, and layer-blur scratches.
    BlurSurfaces = 4,
    /// Imported native-surface GPU texture planes, pending-submit leases, and idle copy-ring slots.
    NativeSurfaceImports = 5,
    /// Mapped GPU upload staging rings (`staging` + `frame_writes`: active, idle, returned, in-flight).
    StagingRings = 6,
    /// GPU instance vertex buffer, globals/clear-quad buffers, and Windfoil fill-pass buffers.
    InstanceBuffers = 7,
}

impl ResourceOwner {
    /// Number of tracked resource owners.
    pub const COUNT: usize = 8;

    /// Every tracked resource owner in canonical slot order.
    pub const ALL: [Self; Self::COUNT] = [
        Self::GpuGlyphAtlas,
        Self::CpuGlyphAtlas,
        Self::ImageAtlas,
        Self::LayerSurfaces,
        Self::BlurSurfaces,
        Self::NativeSurfaceImports,
        Self::StagingRings,
        Self::InstanceBuffers,
    ];

    pub const fn index(self) -> usize {
        self as usize
    }

    /// Stable snake_case owner identifier for exports and diagnostics.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::GpuGlyphAtlas => "gpu_glyph_atlas",
            Self::CpuGlyphAtlas => "cpu_glyph_atlas",
            Self::ImageAtlas => "image_atlas",
            Self::LayerSurfaces => "layer_surfaces",
            Self::BlurSurfaces => "blur_surfaces",
            Self::NativeSurfaceImports => "native_surface_imports",
            Self::StagingRings => "staging_rings",
            Self::InstanceBuffers => "instance_buffers",
        }
    }

    /// Memory domain this owner's bytes belong to.
    #[inline]
    pub const fn domain(self) -> MemoryDomain {
        match self {
            Self::CpuGlyphAtlas => MemoryDomain::CpuHeap,
            Self::GpuGlyphAtlas
            | Self::ImageAtlas
            | Self::LayerSurfaces
            | Self::BlurSurfaces
            | Self::NativeSurfaceImports
            | Self::StagingRings
            | Self::InstanceBuffers => MemoryDomain::GpuLogical,
        }
    }
}

/// Exact logical mip-chain texel footprint:
/// `layers * Σ_{i=0}^{mip_levels-1} max(1, width >> i) * max(1, height >> i) * bpp`.
#[inline]
pub const fn mip_chain_bytes(w: u32, h: u32, mips: u32, layers: u32, bpp: u64) -> u64 {
    if w == 0 || h == 0 || mips == 0 || layers == 0 || bpp == 0 {
        return 0;
    }
    let (mut sum, mut level) = (0u64, 0u32);
    while level < mips {
        let mw = match w.checked_shr(level) {
            Some(v) if v > 0 => v as u64,
            _ => 1,
        };
        let mh = match h.checked_shr(level) {
            Some(v) if v > 0 => v as u64,
            _ => 1,
        };
        sum = sum.saturating_add(mw.saturating_mul(mh).saturating_mul(bpp));
        level += 1;
    }
    sum.saturating_mul(layers as u64)
}

/// Exact logical texel footprint for `texture`, summing across every mip level and array layer.
#[inline]
pub fn texture_logical_bytes(texture: &wgpu::Texture) -> u64 {
    let format = texture.format();
    let (bw, bh) = format.block_dimensions();
    let bpp = u64::from(format.block_copy_size(None).unwrap_or(4));
    let (w, h, mips, layers) = (
        texture.width(),
        texture.height(),
        texture.mip_level_count(),
        texture.depth_or_array_layers(),
    );
    if bw <= 1 && bh <= 1 {
        return mip_chain_bytes(w, h, mips, layers, bpp);
    }
    if w == 0 || h == 0 || mips == 0 || layers == 0 || bpp == 0 {
        return 0;
    }
    let mut sum = 0u64;
    for level in 0..mips {
        let bx = u64::from(w.checked_shr(level).unwrap_or(0).max(1).div_ceil(bw));
        let by = u64::from(h.checked_shr(level).unwrap_or(0).max(1).div_ceil(bh));
        sum = sum.saturating_add(bx.saturating_mul(by).saturating_mul(bpp));
    }
    sum.saturating_mul(u64::from(layers))
}

/// Byte residency counters for a single owner or aggregate.
///
/// Always maintains `used_bytes <= allocated_bytes` and
/// `pinned_bytes + evictable_bytes + in_flight_bytes <= allocated_bytes`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct OwnerResidency {
    /// Total logical backing capacity currently allocated.
    pub allocated_bytes: u64,
    /// Logical bytes actively holding live content (`used_bytes <= allocated_bytes`).
    pub used_bytes: u64,
    /// Bytes pinned by active frame bindings, visible content, or recovery shadows.
    pub pinned_bytes: u64,
    /// Bytes immediately reclaimable by `TrimUnused` or `give_back` / rest.
    pub evictable_bytes: u64,
    /// Bytes referenced by in-flight GPU submissions awaiting completion/retirement.
    pub in_flight_bytes: u64,
    /// Count of distinct backing allocations (textures, buffers, pages, or chunks).
    pub allocations: u32,
}

impl OwnerResidency {
    pub const ZERO: Self = Self {
        allocated_bytes: 0,
        used_bytes: 0,
        pinned_bytes: 0,
        evictable_bytes: 0,
        in_flight_bytes: 0,
        allocations: 0,
    };
    pub fn add_pinned(&mut self, a: u64, u: u64, n: u32) {
        self.add_classified(a, u, a, 0, 0, n);
    }
    pub fn add_evictable(&mut self, a: u64, u: u64, n: u32) {
        self.add_classified(a, u, 0, a, 0, n);
    }
    pub fn add_in_flight(&mut self, a: u64, u: u64, n: u32) {
        self.add_classified(a, u, 0, 0, a, n);
    }

    /// Adds a pre-classified residency breakdown, clamping invariants defensively.
    #[inline]
    pub fn add_classified(
        &mut self,
        allocated: u64,
        used: u64,
        pinned: u64,
        evictable: u64,
        in_flight: u64,
        allocations: u32,
    ) {
        let p = pinned.min(allocated);
        let e = evictable.min(allocated.saturating_sub(p));
        let f = in_flight.min(allocated.saturating_sub(p).saturating_sub(e));
        self.allocated_bytes = self.allocated_bytes.saturating_add(allocated);
        self.used_bytes = self.used_bytes.saturating_add(used.min(allocated));
        self.pinned_bytes = self.pinned_bytes.saturating_add(p);
        self.evictable_bytes = self.evictable_bytes.saturating_add(e);
        self.in_flight_bytes = self.in_flight_bytes.saturating_add(f);
        self.allocations = self.allocations.saturating_add(allocations);
    }

    /// Accumulates `other` into `self` with saturating arithmetic.
    #[inline]
    pub fn add_assign(&mut self, other: Self) {
        self.allocated_bytes = self.allocated_bytes.saturating_add(other.allocated_bytes);
        self.used_bytes = self.used_bytes.saturating_add(other.used_bytes);
        self.pinned_bytes = self.pinned_bytes.saturating_add(other.pinned_bytes);
        self.evictable_bytes = self.evictable_bytes.saturating_add(other.evictable_bytes);
        self.in_flight_bytes = self.in_flight_bytes.saturating_add(other.in_flight_bytes);
        self.allocations = self.allocations.saturating_add(other.allocations);
    }

    /// Returns `true` when all residency accounting invariants hold.
    #[inline]
    pub const fn check_invariants(&self) -> bool {
        let sum = self
            .pinned_bytes
            .saturating_add(self.evictable_bytes)
            .saturating_add(self.in_flight_bytes);
        self.used_bytes <= self.allocated_bytes && sum <= self.allocated_bytes
    }
}

/// Zero-allocation per-window CPU/GPU residency snapshot keyed by `(device_epoch, window_id)`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WindowResidency {
    /// Monotonic GPU device epoch (`DeviceKey::as_u64()`); bumps on device recreate/loss.
    pub device_epoch: u64,
    /// Stable window identifier (`0` for standalone/headless renderer snapshots).
    pub window_id: u64,
    /// Per-owner residency counters indexed by [`ResourceOwner::index`].
    pub owners: [OwnerResidency; ResourceOwner::COUNT],
}

impl WindowResidency {
    /// Creates an empty snapshot for `(device_epoch, window_id)`.
    #[inline]
    pub const fn new(device_epoch: u64, window_id: u64) -> Self {
        Self {
            device_epoch,
            window_id,
            owners: [OwnerResidency::ZERO; ResourceOwner::COUNT],
        }
    }

    pub const fn owner(&self, owner: ResourceOwner) -> OwnerResidency {
        self.owners[owner.index()]
    }
    pub fn owner_mut(&mut self, owner: ResourceOwner) -> &mut OwnerResidency {
        &mut self.owners[owner.index()]
    }
    pub fn iter(&self) -> impl Iterator<Item = (ResourceOwner, OwnerResidency)> + '_ {
        ResourceOwner::ALL
            .into_iter()
            .map(|o| (o, self.owners[o.index()]))
    }
    fn domain_totals(&self, domain: MemoryDomain) -> OwnerResidency {
        let mut total = OwnerResidency::default();
        for o in ResourceOwner::ALL {
            if o.domain() == domain {
                total.add_assign(self.owners[o.index()]);
            }
        }
        total
    }
    /// Sum across [`MemoryDomain::GpuLogical`] owners only (excludes CPU heap owners).
    pub fn gpu_logical_totals(&self) -> OwnerResidency {
        self.domain_totals(MemoryDomain::GpuLogical)
    }
    /// Sum across [`MemoryDomain::CpuHeap`] owners only (excludes GPU logical owners).
    pub fn cpu_heap_totals(&self) -> OwnerResidency {
        self.domain_totals(MemoryDomain::CpuHeap)
    }
    pub fn total_evictable_gpu_bytes(&self) -> u64 {
        self.gpu_logical_totals().evictable_bytes
    }
    pub fn total_evictable_cpu_bytes(&self) -> u64 {
        self.cpu_heap_totals().evictable_bytes
    }
    pub fn check_invariants(&self) -> bool {
        self.owners.iter().all(OwnerResidency::check_invariants)
    }
}

/// Deduplication identity for a resource handle shared across multiple windows on one device.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SharedHandleKey {
    /// Device epoch that owns this handle; bumped on device loss/recreation.
    pub device_epoch: u64,
    /// Resource owner category.
    pub owner: ResourceOwner,
    /// Stable unique handle identifier within `(device_epoch, owner)`.
    pub handle_id: u64,
}

/// One shared allocation recorded in [`ResidencyLedger`] so multi-window owners never double-count.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SharedAllocation {
    pub key: SharedHandleKey,
    pub residency: OwnerResidency,
}

/// Aggregated residency summary across live windows and deduplicated shared handles.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LedgerSummary {
    /// Highest active device epoch seen across included entries (`None` when ledger is empty).
    pub device_epoch: Option<u64>,
    /// Number of live per-window snapshots aggregated.
    pub window_count: usize,
    /// Number of distinct shared handles aggregated (each counted exactly once).
    pub shared_handle_count: usize,
    /// Per-owner totals (exclusive per-window allocations + deduplicated shared allocations).
    pub owners: [OwnerResidency; ResourceOwner::COUNT],
    /// Sum of [`MemoryDomain::GpuLogical`] owners only (never mixed with CPU heap or OS RSS).
    pub gpu_logical: OwnerResidency,
    /// Sum of [`MemoryDomain::CpuHeap`] owners only.
    pub cpu_heap: OwnerResidency,
}

impl LedgerSummary {
    /// Returns aggregated counters for `owner`.
    #[inline]
    pub const fn owner(&self, owner: ResourceOwner) -> OwnerResidency {
        self.owners[owner.index()]
    }

    /// Returns `true` when every owner and domain total satisfies [`OwnerResidency::check_invariants`].
    pub fn check_invariants(&self) -> bool {
        self.owners.iter().all(OwnerResidency::check_invariants)
            && self.gpu_logical.check_invariants()
            && self.cpu_heap.check_invariants()
    }
}

struct SharedEntry {
    residency: OwnerResidency,
    windows: Vec<u64>,
}

/// Multi-window CPU/GPU residency ledger with shared-handle deduplication and device-epoch safety.
#[derive(Default)]
pub struct ResidencyLedger {
    windows: HashMap<u64, WindowResidency>,
    shared: HashMap<SharedHandleKey, SharedEntry>,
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
        let empty = self.shared.get_mut(&key).is_some_and(|e| {
            e.windows.retain(|&id| id != window_id);
            e.windows.is_empty()
        });
        if empty {
            self.shared.remove(&key);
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
        let mut out = String::new();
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
pub(crate) fn publish_window_residency(snapshot: WindowResidency) {
    with_ledger(|l| l.record_window(snapshot));
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn publish_frame_residency_if_enabled(
    renderer: &Renderer,
    window_id: u64,
    atlas: &Atlas,
    images: &ImageAtlas,
) -> Option<WindowResidency> {
    if !residency_tracking_enabled() {
        return None;
    }
    let snap = renderer.residency_snapshot(window_id, Some(atlas), Some(images));
    publish_window_residency(snap);
    Some(snap)
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn remove_window_residency(window_id: u64) {
    with_ledger(|l| l.remove_window(window_id));
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn purge_lost_device_epoch(lost_epoch: u64) {
    with_ledger(|l| {
        let _ = l.purge_device_epoch(lost_epoch);
    });
}

fn set_cpu_atlas(dst: &mut OwnerResidency, c: crate::text::AtlasCpuResidency) {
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
pub(crate) fn runtime_cpu_residency(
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
        out, "{prefix}{} domain={} alloc={} used={} pinned={} evictable={} in_flight={} count={}",
        o.as_str(), o.domain().as_str(), r.allocated_bytes, r.used_bytes, r.pinned_bytes,
        r.evictable_bytes, r.in_flight_bytes, r.allocations,
    ).ok();
}

fn add_import(dst: &mut OwnerResidency, r: crate::native_surface::ImportResidency) {
    dst.add_classified(r.allocated_bytes, r.used_bytes, r.pinned_bytes, r.evictable_bytes, r.in_flight_bytes, r.allocations);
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
        let mut snap = WindowResidency::new(self.device_key().as_u64(), window_id);
        self.fill_glyph_residency(&mut snap, atlas);
        self.fill_image_residency(&mut snap, images);
        self.fill_surface_and_blur_residency(&mut snap);
        self.fill_io_and_buffer_residency(&mut snap);
        snap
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
        for (idx, slot) in self.images.iter().enumerate() {
            let Some((tex, _)) = slot else { continue };
            let alloc = texture_logical_bytes(tex);
            match images.and_then(|ia| ia.pages.get(idx)) {
                Some(p) if p.is_active() && p.is_shown() => {
                    out.add_pinned(alloc, (p.used_pixel_bytes() as u64).min(alloc), 1);
                }
                Some(p) if p.is_active() => {
                    out.add_evictable(alloc, (p.used_pixel_bytes() as u64).min(alloc), 1);
                }
                Some(_) => out.add_evictable(alloc, 0, 1),
                None if images.is_some() => out.add_evictable(alloc, 0, 1),
                None => out.add_pinned(alloc, alloc, 1),
            }
        }
    }

    fn fill_surface_and_blur_residency(&self, snap: &mut WindowResidency) {
        let (mut layers, mut blur) = (OwnerResidency::default(), OwnerResidency::default());
        self.collect_layer_and_blur_residency(&mut layers, &mut blur);

        if let Some((dmg_bytes, current)) = self.retained_damage_residency() {
            let used = if current { dmg_bytes } else { 0 };
            if current && !cfg!(target_os = "macos") {
                layers.add_pinned(dmg_bytes, used, 1);
            } else {
                layers.add_evictable(dmg_bytes, used, 1);
            }
        }
        for bd in &self.backdrops {
            let alloc = texture_logical_bytes(&bd.texture);
            if self.backdrop_used && bd.retention == pass::BackdropRetention::Active {
                blur.add_pinned(alloc, alloc, 1);
            } else {
                blur.add_evictable(alloc, 0, 1);
            }
        }
        if let Some(bb) = &self.backdrop_blur {
            let (pyr_bytes, pyr_allocs, persist, persist_used, persist_allocs) =
                bb.residency_bytes();
            if pyr_bytes > 0 {
                if self.has_backdrop_blur() {
                    blur.add_pinned(pyr_bytes, pyr_bytes, pyr_allocs);
                } else {
                    blur.add_evictable(pyr_bytes, 0, pyr_allocs);
                }
            }
            if persist > 0 {
                if bb.is_idle() {
                    blur.add_evictable(persist, persist_used, persist_allocs);
                } else {
                    blur.add_pinned(persist, persist_used, persist_allocs);
                }
            }
        }
        *snap.owner_mut(ResourceOwner::LayerSurfaces) = layers;
        *snap.owner_mut(ResourceOwner::BlurSurfaces) = blur;
    }

    fn fill_io_and_buffer_residency(&self, snap: &mut WindowResidency) {
        let ns = snap.owner_mut(ResourceOwner::NativeSurfaceImports);
        if let Some(sr) = &self.surfaces {
            add_import(ns, sr.residency());
        }
        if let Some(imp) = &self.surface_importer {
            add_import(ns, imp.residency());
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
        if let variant::Uber::Windfoil { fill, .. } = &self.uber {
            let (bytes, allocs) = fill.buffer_residency();
            ib.add_pinned(bytes, bytes, allocs);
        }
        self.add_pose_residency(ib);
    }

    /// Formats a per-owner residency report line block for `procwatch::alloc::sites` dumps.
    #[cfg(all(feature = "alloc-sites", not(target_arch = "wasm32")))]
    pub(crate) fn format_residency_pools(&self) -> String {
        let snap = self.residency();
        let g = snap.gpu_logical_totals();
        let mut out = String::new();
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
        out
    }
}
