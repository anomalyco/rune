//! Bounded recycle pools for captured retained-layer buffers (`Arc<Vec<Instance>>`, mark buffers,
//! hit-target lists, and commit/composite scratch) on [`PresentBridge`].
//!
//! Retired buffers from displaced or evicted [`RetainedLayerContent`] entries are reclaimed when
//! uniquely owned (`Arc::get_mut`) within both an entry cap (`MAX_POOLED_BUFFERS`) and a total
//! retained byte ceiling (`MAX_POOL_BYTES`), so steady-state captures drain into warm `Vec`
//! capacity with zero heap allocations while preventing small layers from pinning oversized
//! buffers. All pooled buffers are released on [`PresentBridge::rest`] and shutdown.

use std::sync::Arc;

use rune_core::fx::FxHashMap;
use rune_motion::NodeId;
use rune_paint::Instance;

use super::commit::FallbackEntry;
use super::latch::used;
use super::{FallbackPose, PresentBridge};
use crate::content::{
    MAX_OVERLAY_OCCLUDERS, RetainedLayerContent, RetainedLayerSpec, RetainedTargetBinding,
};
use crate::geom::PresentRect;
use crate::types::{HitRegion, RetainedLayerId};

/// Maximum number of recycled buffers retained per pool on one window's [`PresentBridge`].
const MAX_POOLED_BUFFERS: usize = 2;
/// Maximum total Rust heap bytes retained across all recycle pools on one [`PresentBridge`].
/// Native desktop budgets `1.5 MiB` (`12,288` instances) so typical timeline captures (e.g.
/// `5,000` instances / `625 KiB`) still recycle across scroll frames without keeping displaced
/// multi-megabyte buffers parked; `wasm32`, `ios`, and `android` keep `512 KiB`. All pooled
/// buffers still release to `0 B` on [`PresentBridge::rest`] and `clear()`.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
pub(super) const MAX_POOL_BYTES: usize = 1_572_864;
#[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
pub(super) const MAX_POOL_BYTES: usize = 512 << 10;
/// Consecutive commits with zero eligible or live retained layers before dropping pooled buffers.
const EMPTY_COMMIT_CLEAR_GRACE: u8 = 2;
/// Floor below which over-capacity reuse is permitted without allocating a smaller buffer.
const MAX_OVERCAP_FLOOR: usize = 64;

type WheelTarget = (NodeId, PresentRect);
type HelpTarget = (NodeId, PresentRect, usize, Option<usize>);

/// Rebuilds `out` from `targets` in place, preserving `out`'s allocated capacity across commits.
pub(super) fn fill_hit_regions(targets: &[RetainedTargetBinding], out: &mut Vec<HitRegion>) {
    out.clear();
    out.reserve(targets.len());
    out.extend(
        targets
            .iter()
            .map(|t| HitRegion::new(t.target, t.generation, t.local_rect).with_stationary(t.stationary)),
    );
}

/// Uniform interface for poolable vector containers (`Vec<T>` and uniquely-owned `Arc<Vec<T>>`).
trait PooledBuf: Sized {
    fn capacity(&self) -> usize;
    fn cap_bytes(&self) -> usize;
    /// Clears contents if uniquely owned and eligible for pooling; returns `false` if shared.
    fn clear_for_pool(&mut self) -> bool;
    /// Clears contents and reserves `min_cap` if uniquely owned; returns `false` if shared.
    fn reset_with_cap(&mut self, min_cap: usize) -> bool;
    fn empty() -> Self;
    fn with_cap(min_cap: usize) -> Self;
}

impl<T> PooledBuf for Vec<T> {
    #[inline]
    fn capacity(&self) -> usize {
        Vec::capacity(self)
    }
    #[inline]
    fn cap_bytes(&self) -> usize {
        Vec::capacity(self).saturating_mul(core::mem::size_of::<T>())
    }
    #[inline]
    fn clear_for_pool(&mut self) -> bool {
        self.clear();
        true
    }
    #[inline]
    fn reset_with_cap(&mut self, min_cap: usize) -> bool {
        self.clear();
        self.reserve(min_cap);
        true
    }
    #[inline]
    fn empty() -> Self {
        Vec::new()
    }
    #[inline]
    fn with_cap(min_cap: usize) -> Self {
        Vec::with_capacity(min_cap)
    }
}

impl<T> PooledBuf for Arc<Vec<T>> {
    #[inline]
    fn capacity(&self) -> usize {
        Vec::capacity(self)
    }
    #[inline]
    fn cap_bytes(&self) -> usize {
        Vec::capacity(self).saturating_mul(core::mem::size_of::<T>())
    }
    #[inline]
    fn clear_for_pool(&mut self) -> bool {
        if let Some(vec) = Arc::get_mut(self) {
            vec.clear();
            true
        } else {
            false
        }
    }
    #[inline]
    fn reset_with_cap(&mut self, min_cap: usize) -> bool {
        if let Some(vec) = Arc::get_mut(self) {
            vec.clear();
            vec.reserve(min_cap);
            true
        } else {
            false
        }
    }
    #[inline]
    fn empty() -> Self {
        Arc::new(Vec::new())
    }
    #[inline]
    fn with_cap(min_cap: usize) -> Self {
        Arc::new(Vec::with_capacity(min_cap))
    }
}

/// Bounded best-fit recycle pool for one [`PooledBuf`] container type.
struct BufferPool<B>(Vec<B>);

impl<B> Default for BufferPool<B> {
    fn default() -> Self {
        Self(Vec::new())
    }
}

impl<B: PooledBuf> BufferPool<B> {
    #[inline]
    fn len(&self) -> usize {
        self.0.len()
    }

    #[inline]
    fn clear(&mut self) {
        self.0 = Vec::new();
    }

    #[inline]
    fn total_bytes(&self) -> usize {
        self.0.iter().map(PooledBuf::cap_bytes).sum()
    }

    #[inline]
    fn largest_entry(&self) -> Option<(usize, usize)> {
        self.0
            .iter()
            .enumerate()
            .map(|(i, b)| (i, b.cap_bytes()))
            .max_by_key(|&(_, bytes)| bytes)
    }

    #[inline]
    fn evict_at(&mut self, idx: usize) {
        self.0.swap_remove(idx);
    }

    /// Ensures a slot is free for an incoming buffer with `cap`, evicting the smallest pooled
    /// entry only when `cap` is strictly larger.
    fn prepare_slot(&mut self, cap: usize) -> bool {
        if self.0.len() < MAX_POOLED_BUFFERS {
            return true;
        }
        let Some((min_idx, min_cap)) = self
            .0
            .iter()
            .enumerate()
            .map(|(i, b)| (i, b.capacity()))
            .min_by_key(|&(_, c)| c)
        else {
            return false;
        };
        if cap <= min_cap {
            return false;
        }
        self.0.swap_remove(min_idx);
        true
    }

    #[inline]
    fn push(&mut self, buf: B) {
        self.0.push(buf);
    }

    /// Pops the best-fitting pooled buffer (smallest `>= min_cap` within `4×`, else largest
    /// `<= 4×`), or allocates a fresh one when none fits.
    fn take(&mut self, min_cap: usize) -> B {
        if min_cap == 0 {
            return B::empty();
        }
        let max_cap = min_cap.saturating_mul(4).max(MAX_OVERCAP_FLOOR);
        let best = self
            .0
            .iter()
            .enumerate()
            .filter(|(_, b)| {
                let c = b.capacity();
                c >= min_cap && c <= max_cap
            })
            .min_by_key(|(_, b)| b.capacity())
            .map(|(i, _)| i)
            .or_else(|| {
                self.0
                    .iter()
                    .enumerate()
                    .filter(|(_, b)| b.capacity() <= max_cap)
                    .max_by_key(|(_, b)| b.capacity())
                    .map(|(i, _)| i)
            });
        if let Some(idx) = best {
            let mut buf = self.0.swap_remove(idx);
            if buf.reset_with_cap(min_cap) {
                return buf;
            }
        }
        B::with_cap(min_cap)
    }
}

impl<T> BufferPool<Vec<T>> {
    /// Pops a warm pooled vector when final length is not yet known at capture close.
    fn take_warm(&mut self, cap_ceiling: usize) -> Vec<T> {
        let Some((idx, _)) = self
            .0
            .iter()
            .enumerate()
            .map(|(i, v)| (i, v.capacity()))
            .min_by_key(|&(_, c)| c)
        else {
            return Vec::new();
        };
        let mut vec = self.0.swap_remove(idx);
        vec.clear();
        if vec.capacity() > cap_ceiling {
            vec.shrink_to(cap_ceiling);
        }
        vec
    }
}

#[derive(Default)]
struct RecyclePools {
    instances: BufferPool<Arc<Vec<Instance>>>,
    marks: BufferPool<Arc<Vec<u32>>>,
    targets: BufferPool<Vec<RetainedTargetBinding>>,
    wheel_targets: BufferPool<Vec<WheelTarget>>,
    help_targets: BufferPool<Vec<HelpTarget>>,
    overlay_local_rects: BufferPool<Vec<PresentRect>>,
    overlay_occluders: BufferPool<Vec<PresentRect>>,
}

impl RecyclePools {
    fn recycle<B: PooledBuf>(&mut self, mut buf: B, select: fn(&mut Self) -> &mut BufferPool<B>) {
        if !buf.clear_for_pool() {
            return;
        }
        let bytes = buf.cap_bytes();
        if bytes == 0 || bytes > MAX_POOL_BYTES {
            return;
        }
        let cap = buf.capacity();
        if !select(self).prepare_slot(cap) {
            return;
        }
        if self.evict_to_fit(bytes) {
            select(self).push(buf);
        }
    }

    fn evict_to_fit(&mut self, needed_bytes: usize) -> bool {
        if needed_bytes > MAX_POOL_BYTES {
            return false;
        }
        while self.total_bytes().saturating_add(needed_bytes) > MAX_POOL_BYTES {
            if !self.evict_largest() {
                return false;
            }
        }
        true
    }

    fn evict_largest(&mut self) -> bool {
        let candidates = [
            self.instances.largest_entry().map(|(i, b)| (0u8, i, b)),
            self.marks.largest_entry().map(|(i, b)| (1u8, i, b)),
            self.targets.largest_entry().map(|(i, b)| (2u8, i, b)),
            self.wheel_targets.largest_entry().map(|(i, b)| (3u8, i, b)),
            self.help_targets.largest_entry().map(|(i, b)| (4u8, i, b)),
            self.overlay_local_rects
                .largest_entry()
                .map(|(i, b)| (5u8, i, b)),
            self.overlay_occluders
                .largest_entry()
                .map(|(i, b)| (6u8, i, b)),
        ];
        let Some((which, idx, _)) = candidates.into_iter().flatten().max_by_key(|&(_, _, b)| b)
        else {
            return false;
        };
        match which {
            0 => self.instances.evict_at(idx),
            1 => self.marks.evict_at(idx),
            2 => self.targets.evict_at(idx),
            3 => self.wheel_targets.evict_at(idx),
            4 => self.help_targets.evict_at(idx),
            5 => self.overlay_local_rects.evict_at(idx),
            _ => self.overlay_occluders.evict_at(idx),
        }
        true
    }

    fn clear(&mut self) {
        self.instances.clear();
        self.marks.clear();
        self.targets.clear();
        self.wheel_targets.clear();
        self.help_targets.clear();
        self.overlay_local_rects.clear();
        self.overlay_occluders.clear();
    }

    fn total_bytes(&self) -> usize {
        self.instances.total_bytes()
            + self.marks.total_bytes()
            + self.targets.total_bytes()
            + self.wheel_targets.total_bytes()
            + self.help_targets.total_bytes()
            + self.overlay_local_rects.total_bytes()
            + self.overlay_occluders.total_bytes()
    }
}

/// Bounded per-bridge pool of retired capture buffers plus reusable commit & composite scratch.
#[derive(Default)]
pub(super) struct CaptureBufferPool {
    pools: RecyclePools,
    empty_commit_streak: u8,
    pub(super) scratch_hit_regions: Vec<HitRegion>,
    pub(super) scratch_eligible: Vec<(RetainedLayerSpec, RetainedLayerContent)>,
    pub(super) scratch_fallbacks: Vec<FallbackEntry>,
    pub(super) scratch_next_order: Vec<RetainedLayerId>,
    pub(super) scratch_live_ids: Vec<RetainedLayerId>,
    pub(super) scratch_gone: Vec<RetainedLayerId>,
    pub(super) scratch_handled_removed: Vec<RetainedLayerId>,
    pub(super) scratch_fallback_poses: FxHashMap<RetainedLayerId, FallbackPose>,
    pub(super) scratch_composite_plan: Vec<(usize, usize, usize)>,
    pub(super) scratch_content_index: FxHashMap<RetainedLayerId, usize>,
}

impl CaptureBufferPool {
    /// Reclaims uniquely-owned instance/mark `Arc<Vec<_>>` handles and auxiliary `Vec` capacities
    /// from a retired [`RetainedLayerContent`] entry, staying strictly within `MAX_POOL_BYTES`.
    pub(super) fn recycle_content(&mut self, content: RetainedLayerContent) {
        let RetainedLayerContent {
            instances,
            marks,
            targets,
            wheel_targets,
            help_targets,
            overlay_local_rects,
            mut overlay_occluders,
            ..
        } = content;
        self.pools.recycle(instances, |p| &mut p.instances);
        if let Some(m) = marks {
            self.pools.recycle(m, |p| &mut p.marks);
        }
        self.pools.recycle(targets, |p| &mut p.targets);
        self.pools.recycle(wheel_targets, |p| &mut p.wheel_targets);
        self.pools.recycle(help_targets, |p| &mut p.help_targets);
        self.pools
            .recycle(overlay_local_rects, |p| &mut p.overlay_local_rects);
        if overlay_occluders.capacity() > MAX_OVERLAY_OCCLUDERS {
            overlay_occluders.clear();
            overlay_occluders.shrink_to(MAX_OVERLAY_OCCLUDERS);
        }
        self.pools
            .recycle(overlay_occluders, |p| &mut p.overlay_occluders);
    }

    pub(super) fn fill_hit_regions_scratch(&mut self, targets: &[RetainedTargetBinding]) {
        fill_hit_regions(targets, &mut self.scratch_hit_regions);
    }

    /// Drops pooled buffers and scratch after `EMPTY_COMMIT_CLEAR_GRACE` consecutive commits with
    /// zero eligible, live, or fallback retained layers so displaced tab buffers release promptly.
    pub(super) fn note_commit_occupancy(&mut self, empty: bool) {
        if empty {
            self.empty_commit_streak = self.empty_commit_streak.saturating_add(1);
            if self.empty_commit_streak >= EMPTY_COMMIT_CLEAR_GRACE {
                self.clear();
            }
        } else {
            self.empty_commit_streak = 0;
        }
    }

    /// Drops every pooled buffer and scratch allocation (called on `trim_unused()`, `rest()`,
    /// `shutdown()`, and `note_commit_occupancy()`).
    pub(super) fn clear(&mut self) {
        self.pools.clear();
        self.empty_commit_streak = 0;
        self.scratch_hit_regions = Vec::new();
        self.scratch_eligible = Vec::new();
        self.scratch_fallbacks = Vec::new();
        self.scratch_next_order = Vec::new();
        self.scratch_live_ids = Vec::new();
        self.scratch_gone = Vec::new();
        self.scratch_handled_removed = Vec::new();
        self.scratch_fallback_poses = FxHashMap::default();
        self.scratch_composite_plan = Vec::new();
        self.scratch_content_index = FxHashMap::default();
    }

    /// Approximate Rust heap bytes retained across all pooled capture buffers and commit scratch.
    pub(super) fn approx_heap_bytes(&self) -> usize {
        use core::mem::size_of;
        let id_scratch = self
            .scratch_next_order
            .capacity()
            .saturating_add(self.scratch_live_ids.capacity())
            .saturating_add(self.scratch_gone.capacity())
            .saturating_add(self.scratch_handled_removed.capacity())
            .saturating_mul(size_of::<RetainedLayerId>());
        self.pools.total_bytes()
            + self
                .scratch_hit_regions
                .capacity()
                .saturating_mul(size_of::<HitRegion>())
            + self
                .scratch_eligible
                .capacity()
                .saturating_mul(size_of::<(RetainedLayerSpec, RetainedLayerContent)>())
            + self
                .scratch_fallbacks
                .capacity()
                .saturating_mul(size_of::<FallbackEntry>())
            + id_scratch
            + self
                .scratch_fallback_poses
                .capacity()
                .saturating_mul(size_of::<(RetainedLayerId, FallbackPose)>())
            + self
                .scratch_composite_plan
                .capacity()
                .saturating_mul(size_of::<(usize, usize, usize)>())
            + self
                .scratch_content_index
                .capacity()
                .saturating_mul(size_of::<(RetainedLayerId, usize)>())
    }
}

impl PresentBridge {
    /// Pops a recycled uniquely-owned `Arc<Vec<Instance>>` buffer (or allocates a fresh one) with
    /// capacity for at least `min_cap` instances (short-circuits to empty when `min_cap == 0`).
    #[inline]
    pub fn take_pooled_instance_arc(&mut self, min_cap: usize) -> Arc<Vec<Instance>> {
        if !used() {
            return Arc::new(Vec::new());
        }
        self.take_pooled_instance_arc_cold(min_cap)
    }

    #[cold]
    #[inline(never)]
    fn take_pooled_instance_arc_cold(&mut self, min_cap: usize) -> Arc<Vec<Instance>> {
        self.capture_pool.pools.instances.take(min_cap)
    }

    /// Pops a recycled uniquely-owned `Arc<Vec<u32>>` mark buffer (or allocates a fresh one) with
    /// capacity for at least `min_cap` marks (short-circuits to empty when `min_cap == 0`).
    #[inline]
    pub fn take_pooled_mark_arc(&mut self, min_cap: usize) -> Arc<Vec<u32>> {
        if !used() {
            return Arc::new(Vec::new());
        }
        self.take_pooled_mark_arc_cold(min_cap)
    }

    #[cold]
    #[inline(never)]
    fn take_pooled_mark_arc_cold(&mut self, min_cap: usize) -> Arc<Vec<u32>> {
        self.capture_pool.pools.marks.take(min_cap)
    }

    /// Pops a recycled `RetainedTargetBinding` vector with capacity for at least `min_cap` entries.
    #[inline]
    pub fn take_pooled_targets(&mut self, min_cap: usize) -> Vec<RetainedTargetBinding> {
        if !used() {
            return Vec::new();
        }
        self.take_pooled_targets_cold(min_cap)
    }

    #[cold]
    #[inline(never)]
    fn take_pooled_targets_cold(&mut self, min_cap: usize) -> Vec<RetainedTargetBinding> {
        self.capture_pool.pools.targets.take(min_cap)
    }

    /// Pops a recycled wheel-target vector with capacity for at least `min_cap` entries.
    #[inline]
    pub fn take_pooled_wheel_targets(&mut self, min_cap: usize) -> Vec<WheelTarget> {
        if !used() {
            return Vec::new();
        }
        self.take_pooled_wheel_targets_cold(min_cap)
    }

    #[cold]
    #[inline(never)]
    fn take_pooled_wheel_targets_cold(&mut self, min_cap: usize) -> Vec<WheelTarget> {
        self.capture_pool.pools.wheel_targets.take(min_cap)
    }

    /// Pops a recycled help-target vector with capacity for at least `min_cap` entries.
    #[inline]
    pub fn take_pooled_help_targets(&mut self, min_cap: usize) -> Vec<HelpTarget> {
        if !used() {
            return Vec::new();
        }
        self.take_pooled_help_targets_cold(min_cap)
    }

    #[cold]
    #[inline(never)]
    fn take_pooled_help_targets_cold(&mut self, min_cap: usize) -> Vec<HelpTarget> {
        self.capture_pool.pools.help_targets.take(min_cap)
    }

    /// Pops a recycled local `.hit()` overlay vector with capacity for at least `min_cap` entries.
    #[inline]
    pub fn take_pooled_overlay_local_rects(&mut self, min_cap: usize) -> Vec<PresentRect> {
        if !used() {
            return Vec::new();
        }
        self.take_pooled_overlay_local_rects_cold(min_cap)
    }

    #[cold]
    #[inline(never)]
    fn take_pooled_overlay_local_rects_cold(&mut self, min_cap: usize) -> Vec<PresentRect> {
        self.capture_pool.pools.overlay_local_rects.take(min_cap)
    }

    /// Pops a warm higher-z overlay occluder vector (bounded to `MAX_OVERLAY_OCCLUDERS`).
    #[inline]
    pub fn take_pooled_overlay_occluders(&mut self) -> Vec<PresentRect> {
        if !used() {
            return Vec::new();
        }
        self.take_pooled_overlay_occluders_cold()
    }

    #[cold]
    #[inline(never)]
    fn take_pooled_overlay_occluders_cold(&mut self) -> Vec<PresentRect> {
        self.capture_pool
            .pools
            .overlay_occluders
            .take_warm(MAX_OVERLAY_OCCLUDERS)
    }

    /// Number of recycled `Arc<Vec<Instance>>` buffers currently waiting in the bridge pool.
    #[doc(hidden)]
    #[inline]
    pub fn pooled_instance_arc_count(&self) -> usize {
        if !used() {
            return 0;
        }
        self.capture_pool.pools.instances.len()
    }
}
