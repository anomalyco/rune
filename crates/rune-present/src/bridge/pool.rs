//! Bounded recycle pools for captured retained-layer buffers (`Arc<Vec<Instance>>`, mark buffers,
//! hit-target lists, and commit hit-region scratch) on [`PresentBridge`].
//!
//! Retired buffers from displaced or evicted [`RetainedLayerContent`] entries are reclaimed when
//! uniquely owned (`Arc::get_mut`) within both an entry cap (`MAX_POOLED_BUFFERS`) and a total
//! retained byte ceiling (`MAX_POOL_BYTES`), so steady-state captures drain into warm `Vec`
//! capacity with zero heap allocations while preventing small layers from pinning oversized
//! buffers. All pooled buffers are released on [`PresentBridge::rest`] and shutdown.

use std::sync::Arc;

use rune_motion::NodeId;
use rune_paint::Instance;
use rune_core::fx::FxHashMap;

use super::{FallbackPose, PresentBridge};
use super::commit::FallbackEntry;
use crate::content::{
    MAX_OVERLAY_OCCLUDERS, RetainedLayerContent, RetainedLayerSpec, RetainedTargetBinding,
};
use crate::geom::PresentRect;
use crate::types::{HitRegion, RetainedLayerId};

/// Maximum number of recycled buffers retained per pool on one window's [`PresentBridge`].
const MAX_POOLED_BUFFERS: usize = 2;
/// Maximum total Rust heap bytes retained across all recycle pools on one [`PresentBridge`].
/// Native desktop budgets `4 MiB` so timeline captures above `4,096` instances (`512 KiB`) recycle
/// across scroll frames instead of reallocating every frame; `wasm32`, `ios`, and `android` keep
/// `512 KiB`. All pooled buffers still release to `0 B` on [`PresentBridge::rest`] and `clear()`.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
pub(super) const MAX_POOL_BYTES: usize = 4 << 20;
#[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
pub(super) const MAX_POOL_BYTES: usize = 512 << 10;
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
            .map(|t| HitRegion::new(t.target, t.generation, t.local_rect)),
    );
}

/// Bounded per-bridge pool of retired capture buffers plus reusable commit hit-region scratch.
#[derive(Default)]
pub(super) struct CaptureBufferPool {
    free_instance_arcs: Vec<Arc<Vec<Instance>>>,
    free_mark_arcs: Vec<Arc<Vec<u32>>>,
    free_targets: Vec<Vec<RetainedTargetBinding>>,
    free_wheel_targets: Vec<Vec<WheelTarget>>,
    free_help_targets: Vec<Vec<HelpTarget>>,
    free_overlay_local_rects: Vec<Vec<PresentRect>>,
    free_overlay_occluders: Vec<Vec<PresentRect>>,
    pub(super) scratch_hit_regions: Vec<HitRegion>,
    pub(super) scratch_eligible: Vec<(RetainedLayerSpec, RetainedLayerContent)>,
    pub(super) scratch_fallbacks: Vec<FallbackEntry>,
    pub(super) scratch_next_order: Vec<RetainedLayerId>,
    pub(super) scratch_live_ids: Vec<RetainedLayerId>,
    pub(super) scratch_gone: Vec<RetainedLayerId>,
    pub(super) scratch_handled_removed: Vec<RetainedLayerId>,
    pub(super) scratch_fallback_poses: FxHashMap<RetainedLayerId, FallbackPose>,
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
            overlay_occluders,
            ..
        } = content;
        self.recycle_instance_arc(instances);
        if let Some(m) = marks {
            self.recycle_mark_arc(m);
        }
        self.recycle_targets(targets);
        self.recycle_wheel_targets(wheel_targets);
        self.recycle_help_targets(help_targets);
        self.recycle_overlay_local_rects(overlay_local_rects);
        self.recycle_overlay_occluders(overlay_occluders);
    }

    fn recycle_instance_arc(&mut self, mut arc: Arc<Vec<Instance>>) {
        let Some(vec) = Arc::get_mut(&mut arc) else {
            return;
        };
        let bytes = vec.capacity().saturating_mul(core::mem::size_of::<Instance>());
        if bytes == 0 || bytes > MAX_POOL_BYTES {
            return;
        }
        vec.clear();
        let cap = vec.capacity();
        if self.free_instance_arcs.len() >= MAX_POOLED_BUFFERS {
            let Some((min_idx, min_cap)) = self
                .free_instance_arcs
                .iter()
                .enumerate()
                .map(|(i, a)| (i, a.capacity()))
                .min_by_key(|&(_, c)| c)
            else {
                return;
            };
            if cap <= min_cap {
                return;
            }
            self.free_instance_arcs.swap_remove(min_idx);
        }
        if self.evict_to_fit(bytes) {
            self.free_instance_arcs.push(arc);
        }
    }

    fn recycle_mark_arc(&mut self, mut arc: Arc<Vec<u32>>) {
        let Some(vec) = Arc::get_mut(&mut arc) else {
            return;
        };
        let bytes = vec.capacity().saturating_mul(core::mem::size_of::<u32>());
        if bytes == 0 || bytes > MAX_POOL_BYTES {
            return;
        }
        vec.clear();
        let cap = vec.capacity();
        if self.free_mark_arcs.len() >= MAX_POOLED_BUFFERS {
            let Some((min_idx, min_cap)) = self
                .free_mark_arcs
                .iter()
                .enumerate()
                .map(|(i, a)| (i, a.capacity()))
                .min_by_key(|&(_, c)| c)
            else {
                return;
            };
            if cap <= min_cap {
                return;
            }
            self.free_mark_arcs.swap_remove(min_idx);
        }
        if self.evict_to_fit(bytes) {
            self.free_mark_arcs.push(arc);
        }
    }

    fn recycle_targets(&mut self, vec: Vec<RetainedTargetBinding>) {
        let bytes = vec
            .capacity()
            .saturating_mul(core::mem::size_of::<RetainedTargetBinding>());
        if bytes == 0 || bytes > MAX_POOL_BYTES {
            return;
        }
        if Self::prepare_vec_slot(&mut self.free_targets, vec.capacity()) && self.evict_to_fit(bytes)
        {
            let mut v = vec;
            v.clear();
            self.free_targets.push(v);
        }
    }

    fn recycle_wheel_targets(&mut self, vec: Vec<WheelTarget>) {
        let bytes = vec
            .capacity()
            .saturating_mul(core::mem::size_of::<WheelTarget>());
        if bytes == 0 || bytes > MAX_POOL_BYTES {
            return;
        }
        if Self::prepare_vec_slot(&mut self.free_wheel_targets, vec.capacity())
            && self.evict_to_fit(bytes)
        {
            let mut v = vec;
            v.clear();
            self.free_wheel_targets.push(v);
        }
    }

    fn recycle_help_targets(&mut self, vec: Vec<HelpTarget>) {
        let bytes = vec
            .capacity()
            .saturating_mul(core::mem::size_of::<HelpTarget>());
        if bytes == 0 || bytes > MAX_POOL_BYTES {
            return;
        }
        if Self::prepare_vec_slot(&mut self.free_help_targets, vec.capacity())
            && self.evict_to_fit(bytes)
        {
            let mut v = vec;
            v.clear();
            self.free_help_targets.push(v);
        }
    }

    fn recycle_overlay_local_rects(&mut self, vec: Vec<PresentRect>) {
        let bytes = vec
            .capacity()
            .saturating_mul(core::mem::size_of::<PresentRect>());
        if bytes == 0 || bytes > MAX_POOL_BYTES {
            return;
        }
        if Self::prepare_vec_slot(&mut self.free_overlay_local_rects, vec.capacity())
            && self.evict_to_fit(bytes)
        {
            let mut v = vec;
            v.clear();
            self.free_overlay_local_rects.push(v);
        }
    }

    fn recycle_overlay_occluders(&mut self, mut vec: Vec<PresentRect>) {
        if vec.capacity() > MAX_OVERLAY_OCCLUDERS {
            vec.clear();
            vec.shrink_to(MAX_OVERLAY_OCCLUDERS);
        }
        let bytes = vec
            .capacity()
            .saturating_mul(core::mem::size_of::<PresentRect>());
        if bytes == 0 || bytes > MAX_POOL_BYTES {
            return;
        }
        if Self::prepare_vec_slot(&mut self.free_overlay_occluders, vec.capacity())
            && self.evict_to_fit(bytes)
        {
            vec.clear();
            self.free_overlay_occluders.push(vec);
        }
    }

    fn prepare_vec_slot<T>(pool: &mut Vec<Vec<T>>, cap: usize) -> bool {
        if pool.len() < MAX_POOLED_BUFFERS {
            return true;
        }
        let Some((min_idx, min_cap)) = pool
            .iter()
            .enumerate()
            .map(|(i, v)| (i, v.capacity()))
            .min_by_key(|&(_, c)| c)
        else {
            return false;
        };
        if cap <= min_cap {
            return false;
        }
        pool.swap_remove(min_idx);
        true
    }

    /// Evicts the largest-byte pooled entries until `needed_bytes` fits within `MAX_POOL_BYTES`.
    fn evict_to_fit(&mut self, needed_bytes: usize) -> bool {
        if needed_bytes > MAX_POOL_BYTES {
            return false;
        }
        while self.pooled_bytes().saturating_add(needed_bytes) > MAX_POOL_BYTES {
            if !self.evict_largest_pooled() {
                return false;
            }
        }
        true
    }

    fn evict_largest_pooled(&mut self) -> bool {
        fn max_arc<T>(pool: &[Arc<Vec<T>>]) -> Option<(usize, usize)> {
            pool.iter()
                .enumerate()
                .map(|(i, a)| (i, a.capacity().saturating_mul(core::mem::size_of::<T>())))
                .max_by_key(|&(_, b)| b)
        }
        fn max_vec<T>(pool: &[Vec<T>]) -> Option<(usize, usize)> {
            pool.iter()
                .enumerate()
                .map(|(i, v)| (i, v.capacity().saturating_mul(core::mem::size_of::<T>())))
                .max_by_key(|&(_, b)| b)
        }
        let candidates = [
            max_arc(&self.free_instance_arcs).map(|(i, b)| (0u8, i, b)),
            max_arc(&self.free_mark_arcs).map(|(i, b)| (1u8, i, b)),
            max_vec(&self.free_targets).map(|(i, b)| (2u8, i, b)),
            max_vec(&self.free_wheel_targets).map(|(i, b)| (3u8, i, b)),
            max_vec(&self.free_help_targets).map(|(i, b)| (4u8, i, b)),
            max_vec(&self.free_overlay_local_rects).map(|(i, b)| (5u8, i, b)),
            max_vec(&self.free_overlay_occluders).map(|(i, b)| (6u8, i, b)),
        ];
        let Some((which, idx, _)) = candidates.into_iter().flatten().max_by_key(|&(_, _, b)| b)
        else {
            return false;
        };
        match which {
            0 => {
                self.free_instance_arcs.swap_remove(idx);
            }
            1 => {
                self.free_mark_arcs.swap_remove(idx);
            }
            2 => {
                self.free_targets.swap_remove(idx);
            }
            3 => {
                self.free_wheel_targets.swap_remove(idx);
            }
            4 => {
                self.free_help_targets.swap_remove(idx);
            }
            5 => {
                self.free_overlay_local_rects.swap_remove(idx);
            }
            _ => {
                self.free_overlay_occluders.swap_remove(idx);
            }
        }
        true
    }

    fn take_arc<T>(pool: &mut Vec<Arc<Vec<T>>>, min_cap: usize) -> Arc<Vec<T>> {
        if min_cap == 0 {
            return Arc::new(Vec::new());
        }
        let max_cap = min_cap.saturating_mul(4).max(MAX_OVERCAP_FLOOR);
        let best = pool
            .iter()
            .enumerate()
            .filter(|(_, a)| {
                let c = a.capacity();
                c >= min_cap && c <= max_cap
            })
            .min_by_key(|(_, a)| a.capacity())
            .map(|(i, _)| i)
            .or_else(|| {
                pool.iter()
                    .enumerate()
                    .filter(|(_, a)| a.capacity() <= max_cap)
                    .max_by_key(|(_, a)| a.capacity())
                    .map(|(i, _)| i)
            });
        if let Some(idx) = best {
            let mut arc = pool.swap_remove(idx);
            if let Some(vec) = Arc::get_mut(&mut arc) {
                vec.clear();
                vec.reserve(min_cap);
                return arc;
            }
        }
        Arc::new(Vec::with_capacity(min_cap))
    }

    fn take_vec<T>(pool: &mut Vec<Vec<T>>, min_cap: usize) -> Vec<T> {
        if min_cap == 0 {
            return Vec::new();
        }
        let max_cap = min_cap.saturating_mul(4).max(MAX_OVERCAP_FLOOR);
        let best = pool
            .iter()
            .enumerate()
            .filter(|(_, v)| {
                let c = v.capacity();
                c >= min_cap && c <= max_cap
            })
            .min_by_key(|(_, v)| v.capacity())
            .map(|(i, _)| i)
            .or_else(|| {
                pool.iter()
                    .enumerate()
                    .filter(|(_, v)| v.capacity() <= max_cap)
                    .max_by_key(|(_, v)| v.capacity())
                    .map(|(i, _)| i)
            });
        if let Some(idx) = best {
            let mut vec = pool.swap_remove(idx);
            vec.clear();
            vec.reserve(min_cap);
            return vec;
        }
        Vec::with_capacity(min_cap)
    }

    /// Pops a warm pooled vector when final length is not yet known at capture close.
    fn take_warm_vec<T>(pool: &mut Vec<Vec<T>>, cap_ceiling: usize) -> Vec<T> {
        let Some((idx, _)) = pool
            .iter()
            .enumerate()
            .map(|(i, v)| (i, v.capacity()))
            .min_by_key(|&(_, c)| c)
        else {
            return Vec::new();
        };
        let mut vec = pool.swap_remove(idx);
        vec.clear();
        if vec.capacity() > cap_ceiling {
            vec.shrink_to(cap_ceiling);
        }
        vec
    }

    pub(super) fn fill_hit_regions_scratch(&mut self, targets: &[RetainedTargetBinding]) {
        fill_hit_regions(targets, &mut self.scratch_hit_regions);
    }

    /// Drops every pooled buffer and scratch allocation (called on `rest()` and `shutdown()`).
    pub(super) fn clear(&mut self) {
        self.free_instance_arcs = Vec::new();
        self.free_mark_arcs = Vec::new();
        self.free_targets = Vec::new();
        self.free_wheel_targets = Vec::new();
        self.free_help_targets = Vec::new();
        self.free_overlay_local_rects = Vec::new();
        self.free_overlay_occluders = Vec::new();
        self.scratch_hit_regions = Vec::new();
        self.scratch_eligible = Vec::new();
        self.scratch_fallbacks = Vec::new();
        self.scratch_next_order = Vec::new();
        self.scratch_live_ids = Vec::new();
        self.scratch_gone = Vec::new();
        self.scratch_handled_removed = Vec::new();
        self.scratch_fallback_poses = FxHashMap::default();
    }

    fn pooled_bytes(&self) -> usize {
        fn arc_bytes<T>(pool: &[Arc<Vec<T>>]) -> usize {
            pool.iter()
                .map(|a| a.capacity().saturating_mul(core::mem::size_of::<T>()))
                .sum()
        }
        fn vec_bytes<T>(pool: &[Vec<T>]) -> usize {
            pool.iter()
                .map(|v| v.capacity().saturating_mul(core::mem::size_of::<T>()))
                .sum()
        }
        arc_bytes(&self.free_instance_arcs)
            + arc_bytes(&self.free_mark_arcs)
            + vec_bytes(&self.free_targets)
            + vec_bytes(&self.free_wheel_targets)
            + vec_bytes(&self.free_help_targets)
            + vec_bytes(&self.free_overlay_local_rects)
            + vec_bytes(&self.free_overlay_occluders)
    }

    /// Approximate Rust heap bytes retained across all pooled capture buffers and commit scratch.
    pub(super) fn approx_heap_bytes(&self) -> usize {
        let id_scratch = self
            .scratch_next_order
            .capacity()
            .saturating_add(self.scratch_live_ids.capacity())
            .saturating_add(self.scratch_gone.capacity())
            .saturating_add(self.scratch_handled_removed.capacity())
            .saturating_mul(core::mem::size_of::<RetainedLayerId>());
        self.pooled_bytes()
            + self
                .scratch_hit_regions
                .capacity()
                .saturating_mul(core::mem::size_of::<HitRegion>())
            + self
                .scratch_eligible
                .capacity()
                .saturating_mul(core::mem::size_of::<(RetainedLayerSpec, RetainedLayerContent)>())
            + self
                .scratch_fallbacks
                .capacity()
                .saturating_mul(core::mem::size_of::<FallbackEntry>())
            + id_scratch
            + self
                .scratch_fallback_poses
                .capacity()
                .saturating_mul(core::mem::size_of::<(RetainedLayerId, FallbackPose)>())
    }
}

impl PresentBridge {
    /// Pops a recycled uniquely-owned `Arc<Vec<Instance>>` buffer (or allocates a fresh one) with
    /// capacity for at least `min_cap` instances (short-circuits to empty when `min_cap == 0`).
    #[inline]
    pub fn take_pooled_instance_arc(&mut self, min_cap: usize) -> Arc<Vec<Instance>> {
        CaptureBufferPool::take_arc(&mut self.capture_pool.free_instance_arcs, min_cap)
    }

    /// Pops a recycled uniquely-owned `Arc<Vec<u32>>` mark buffer (or allocates a fresh one) with
    /// capacity for at least `min_cap` marks (short-circuits to empty when `min_cap == 0`).
    #[inline]
    pub fn take_pooled_mark_arc(&mut self, min_cap: usize) -> Arc<Vec<u32>> {
        CaptureBufferPool::take_arc(&mut self.capture_pool.free_mark_arcs, min_cap)
    }

    /// Pops a recycled `RetainedTargetBinding` vector with capacity for at least `min_cap` entries.
    #[inline]
    pub fn take_pooled_targets(&mut self, min_cap: usize) -> Vec<RetainedTargetBinding> {
        CaptureBufferPool::take_vec(&mut self.capture_pool.free_targets, min_cap)
    }

    /// Pops a recycled wheel-target vector with capacity for at least `min_cap` entries.
    #[inline]
    pub fn take_pooled_wheel_targets(&mut self, min_cap: usize) -> Vec<WheelTarget> {
        CaptureBufferPool::take_vec(&mut self.capture_pool.free_wheel_targets, min_cap)
    }

    /// Pops a recycled help-target vector with capacity for at least `min_cap` entries.
    #[inline]
    pub fn take_pooled_help_targets(&mut self, min_cap: usize) -> Vec<HelpTarget> {
        CaptureBufferPool::take_vec(&mut self.capture_pool.free_help_targets, min_cap)
    }

    /// Pops a recycled local `.hit()` overlay vector with capacity for at least `min_cap` entries.
    #[inline]
    pub fn take_pooled_overlay_local_rects(&mut self, min_cap: usize) -> Vec<PresentRect> {
        CaptureBufferPool::take_vec(&mut self.capture_pool.free_overlay_local_rects, min_cap)
    }

    /// Pops a warm higher-z overlay occluder vector (bounded to `MAX_OVERLAY_OCCLUDERS`).
    #[inline]
    pub fn take_pooled_overlay_occluders(&mut self) -> Vec<PresentRect> {
        CaptureBufferPool::take_warm_vec(
            &mut self.capture_pool.free_overlay_occluders,
            MAX_OVERLAY_OCCLUDERS,
        )
    }

    /// Number of recycled `Arc<Vec<Instance>>` buffers currently waiting in the bridge pool.
    #[doc(hidden)]
    #[inline]
    pub fn pooled_instance_arc_count(&self) -> usize {
        self.capture_pool.free_instance_arcs.len()
    }
}
