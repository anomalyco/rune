//! Public types, traits, scope helpers, and head/tail sizing math for [`super`].

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Weak};

use crate::pixels::FrameInner;

/// Side-length ceiling (in pixels) for shared tail shelf pages when a GPU residency budget is
/// active. Levels with `max(width, height) > BUDGET_HEAD_THRESHOLD` live in standalone per-image
/// head textures; levels `<= BUDGET_HEAD_THRESHOLD` live on shared fixed-size tail pages.
pub const BUDGET_HEAD_THRESHOLD: u32 = 64;

/// Process-wide GPU texture residency budget for images loaded through [`crate::ImageCache`].
///
/// Configure via [`crate::ImageCache::set_gpu_budget`] (or `App::image_gpu_budget`). Passing
/// `None` restores Rune's default draw-only texture lifetime.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GpuBudget {
    /// Maximum bytes of non-volatile resident [`crate::ImageCache`] head textures kept across
    /// frames. Shared tail pages (`<= 64 px`) are accounted separately in [`GpuStats::tail_bytes`]
    /// and never crowd out heads.
    pub resident: u64,
    /// Maximum bytes of purgeable (`volatile`) [`crate::ImageCache`] head textures kept past
    /// `resident`. Backends without purgeable memory treat volatile textures as freed immediately.
    pub volatile: u64,
}

/// Process-wide GPU image texture residency snapshot returned by [`crate::ImageCache::gpu_stats`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GpuStats {
    /// Total logical GPU bytes of non-volatile resident [`crate::ImageCache`] head textures.
    pub resident_bytes: u64,
    /// Total logical GPU bytes of purgeable (`volatile`) [`crate::ImageCache`] head textures.
    pub volatile_bytes: u64,
    /// Total logical GPU bytes of shared fixed-size tail pages (`<= 64 px`) across live
    /// [`crate::ImageCache`] images, accounted outside `resident_bytes` and freed when their last
    /// image handle drops.
    pub tail_bytes: u64,
    /// Total number of live [`crate::ImageCache`] GPU textures (resident heads + volatile heads +
    /// active shared tail pages).
    pub textures: usize,
    /// Logical GPU bytes of unmanaged [`crate::Pixels`] and non-cache atlas pages outside the
    /// [`crate::ImageCache`] residency budget.
    pub unmanaged_bytes: u64,
}

/// Lifecycle state of a budgeted standalone head texture.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HeadState {
    /// Pinned non-volatile in GPU memory and eligible for immediate sampling.
    Resident,
    /// Marked purgeable (`MTLPurgeableState.volatile` on Metal). Must be promoted via
    /// [`super::touch_or_promote_head`] before sampling.
    Volatile,
}

/// Outcome of probing or promoting a budgeted head texture during frame placement.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HeadLookup {
    /// Head is pinned non-volatile and marked used in this frame, carrying its monotonic GPU
    /// allocation identity (`alloc_id`) so cross-window atlases always detect eviction + reload
    /// even when pixel `generation` is unchanged.
    Resident(u64),
    /// Head was `Volatile` and the OS reclaimed its backing memory (`MTLPurgeableState.empty`);
    /// the stale texture has been released and the caller must draw its tail / reload.
    Purged,
    /// Head is not resident in this scope (evicted or never uploaded).
    Missing,
}

/// Type-erased GPU control handle for a budgeted head texture, implemented in `rune-render`.
///
/// Every method is invoked strictly outside the global residency coordinator mutex.
#[doc(hidden)]
pub trait GpuHeadControl: Send + Sync + 'static {
    /// Marks the underlying GPU texture purgeable (`MTLPurgeableState.volatile` on Metal).
    /// Returns `true` if the backend supports purgeable memory and kept the texture volatile,
    /// or `false` if the backend lacks purgeable memory (caller should drop/evict it instead).
    fn set_volatile(&self) -> bool;

    /// Promotes a `Volatile` GPU texture back to `NonVolatile`.
    /// Returns `true` if the backing pages are still intact and safe to sample, or `false` if the
    /// OS purged them (`MTLPurgeableState.empty`).
    fn make_non_volatile(&self) -> bool;

    /// Test hook: empties the underlying purgeable texture (`MTLPurgeableState.empty`) so tests
    /// can deterministically exercise OS reclamation.
    fn purge_empty_for_test(&self) -> bool {
        false
    }

    /// Immediately releases the underlying GPU texture and clears any `GpuResidentSlot` reference.
    fn release(&self);
}

/// Registration record passed when a new head texture is created or adopted.
#[doc(hidden)]
pub struct HeadRegistration {
    pub scope: u64,
    pub source_id: u64,
    pub generation: u64,
    pub bytes: u64,
    pub(crate) live: Weak<FrameInner>,
    pub atlas_id: Option<u64>,
    pub control: Option<Arc<dyn GpuHeadControl>>,
    pub supports_purgeable: bool,
}

/// Result returned to [`crate::pixels::ImageAtlas::end_frame`] after global budget enforcement.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct EndFrameBudgetPlan {
    /// Kept for compatibility; tails live outside `budget.resident` and are freed only when their
    /// last image handle drops, so this is always `0`.
    pub excess_tail_bytes: u64,
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum ResidencyEvent {
    HeadEvicted { scope: u64, source_id: u64, generation: u64 },
    SourceDropped { source_id: u64 },
}

const DEVICE_SCOPE_BIT: u64 = 1u64 << 63;

/// Scope key for heads owned by a shared GPU device uploader (`device_key`).
#[doc(hidden)]
#[inline]
pub const fn device_scope(device_key: u64) -> u64 {
    DEVICE_SCOPE_BIT | device_key
}

/// Scope key for heads owned by a standalone CPU / headless `ImageAtlas` (`atlas_id`).
#[doc(hidden)]
#[inline]
pub const fn atlas_scope(atlas_id: u64) -> u64 {
    atlas_id & !DEVICE_SCOPE_BIT
}

/// Allocates a process-unique non-zero [`crate::pixels::ImageAtlas`] identity.
pub(crate) fn next_atlas_id() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    loop {
        let id = NEXT.fetch_add(1, Ordering::Relaxed) & !DEVICE_SCOPE_BIT;
        if id != 0 {
            return id;
        }
    }
}

/// Allocates a process-unique non-zero monotonic GPU head allocation identity.
pub(crate) fn next_gpu_alloc_id() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    loop {
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        if id != 0 {
            return id;
        }
    }
}

/// Whether `w × h` belongs to a budgeted image's standalone head (`max(w, h) > 64`).
#[doc(hidden)]
#[inline]
pub const fn is_budget_head_level(w: u32, h: u32) -> bool {
    w > BUDGET_HEAD_THRESHOLD || h > BUDGET_HEAD_THRESHOLD
}

/// Whether `w × h` belongs to a budgeted image's shared tail (`max(w, h) <= 64`).
#[doc(hidden)]
#[inline]
pub const fn is_budget_tail_level(w: u32, h: u32) -> bool {
    !is_budget_head_level(w, h)
}

/// Counts leading mip levels of `base_size` (out of `mip_count`) whose long side exceeds
/// [`BUDGET_HEAD_THRESHOLD`]. Returns `0` for tail-only images (`<= 64 px`).
#[doc(hidden)]
pub fn head_mip_count(base_size: [u32; 2], mip_count: usize) -> usize {
    let mut count = 0usize;
    while count < mip_count {
        let (mw, mh) = crate::mips::mip_dimensions(base_size[0], base_size[1], count);
        if !is_budget_head_level(mw, mh) {
            break;
        }
        count += 1;
    }
    count
}

/// Returns the first tail mip level (`max(w, h) <= 64`) of `base_size` within `0..mip_count`, if
/// any exists.
#[doc(hidden)]
pub fn first_tail_level(base_size: [u32; 2], mip_count: usize) -> Option<(usize, u32, u32)> {
    let head = head_mip_count(base_size, mip_count);
    if head < mip_count {
        let (mw, mh) = crate::mips::mip_dimensions(base_size[0], base_size[1], head);
        if mw > 0 && mh > 0 {
            return Some((head, mw, mh));
        }
    }
    None
}

/// Exact RGBA8 byte sum of mip levels `0..head_mip_count(base_size, mip_count)`.
#[doc(hidden)]
pub fn rgba_head_bytes(base_size: [u32; 2], mip_count: usize) -> u64 {
    let head = head_mip_count(base_size, mip_count);
    let mut total = 0u64;
    for lv in 0..head {
        let (mw, mh) = crate::mips::mip_dimensions(base_size[0], base_size[1], lv);
        total = total.saturating_add(u64::from(mw).saturating_mul(u64::from(mh)).saturating_mul(4));
    }
    total
}

/// Exact block-compressed byte sum of mip levels `0..head_mip_count(base_size, mip_count)`.
#[doc(hidden)]
pub fn block_head_bytes(
    format: crate::BlockFormat,
    base_size: [u32; 2],
    mip_count: usize,
) -> u64 {
    let head = head_mip_count(base_size, mip_count);
    let mut total = 0u64;
    for lv in 0..head {
        let (mw, mh) = crate::mips::mip_dimensions(base_size[0], base_size[1], lv);
        if let Some(bytes) = format.level_byte_len(mw, mh) {
            total = total.saturating_add(bytes as u64);
        }
    }
    total
}