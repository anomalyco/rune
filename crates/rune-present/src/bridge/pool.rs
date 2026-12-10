//! Bounded recycle pools for captured retained-layer buffers (`Arc<Vec<Instance>>`, mark buffers,
//! hit-target lists, and commit hit-region scratch) on [`PresentBridge`].
//!
//! Retired buffers from displaced or evicted [`RetainedLayerContent`] entries are reclaimed when
//! uniquely owned (`Arc::get_mut`) so steady-state retained captures drain straight into warm
//! `Vec` capacity with zero heap allocations, and released completely on [`PresentBridge::rest`].

use std::sync::Arc;

use rune_motion::NodeId;
use rune_paint::Instance;

use super::PresentBridge;
use crate::content::{RetainedLayerContent, RetainedTargetBinding};
use crate::geom::PresentRect;
use crate::types::HitRegion;

/// Maximum number of recycled buffers retained per pool on one window's [`PresentBridge`].
const MAX_POOLED_BUFFERS: usize = 8;

type WheelTarget = (NodeId, PresentRect);
type HelpTarget = (NodeId, PresentRect, usize, Option<usize>);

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
}

impl CaptureBufferPool {
    /// Reclaims uniquely-owned instance/mark `Arc<Vec<_>>` handles and auxiliary `Vec` capacities
    /// from a retired [`RetainedLayerContent`] entry.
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
        Self::push_arc(&mut self.free_instance_arcs, instances);
        if let Some(m) = marks {
            Self::push_arc(&mut self.free_mark_arcs, m);
        }
        Self::push_vec(&mut self.free_targets, targets);
        Self::push_vec(&mut self.free_wheel_targets, wheel_targets);
        Self::push_vec(&mut self.free_help_targets, help_targets);
        Self::push_vec(&mut self.free_overlay_local_rects, overlay_local_rects);
        Self::push_vec(&mut self.free_overlay_occluders, overlay_occluders);
    }

    fn push_arc<T>(pool: &mut Vec<Arc<Vec<T>>>, mut arc: Arc<Vec<T>>) {
        let Some(vec) = Arc::get_mut(&mut arc) else {
            return;
        };
        let cap = vec.capacity();
        if cap == 0 {
            return;
        }
        vec.clear();
        if pool.len() < MAX_POOLED_BUFFERS {
            pool.push(arc);
        } else if let Some((min_idx, min_cap)) = pool
            .iter()
            .enumerate()
            .map(|(i, a)| (i, a.capacity()))
            .min_by_key(|&(_, c)| c)
            && cap > min_cap
        {
            pool[min_idx] = arc;
        }
    }

    fn take_arc<T>(pool: &mut Vec<Arc<Vec<T>>>, min_cap: usize) -> Arc<Vec<T>> {
        let best = pool
            .iter()
            .enumerate()
            .filter(|(_, a)| a.capacity() >= min_cap)
            .min_by_key(|(_, a)| a.capacity())
            .map(|(i, _)| i)
            .or_else(|| {
                pool.iter()
                    .enumerate()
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

    fn push_vec<T>(pool: &mut Vec<Vec<T>>, mut vec: Vec<T>) {
        let cap = vec.capacity();
        if cap == 0 {
            return;
        }
        vec.clear();
        if pool.len() < MAX_POOLED_BUFFERS {
            pool.push(vec);
        } else if let Some((min_idx, min_cap)) = pool
            .iter()
            .enumerate()
            .map(|(i, v)| (i, v.capacity()))
            .min_by_key(|&(_, c)| c)
            && cap > min_cap
        {
            pool[min_idx] = vec;
        }
    }

    fn take_vec<T>(pool: &mut Vec<Vec<T>>, min_cap: usize) -> Vec<T> {
        let best = pool
            .iter()
            .enumerate()
            .filter(|(_, v)| v.capacity() >= min_cap)
            .min_by_key(|(_, v)| v.capacity())
            .map(|(i, _)| i)
            .or_else(|| {
                pool.iter()
                    .enumerate()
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

    pub(super) fn fill_hit_regions_scratch(&mut self, targets: &[RetainedTargetBinding]) {
        self.scratch_hit_regions.clear();
        self.scratch_hit_regions.reserve(targets.len());
        self.scratch_hit_regions
            .extend(targets.iter().map(|t| HitRegion::new(t.target, t.generation, t.local_rect)));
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
    }

    /// Approximate Rust heap bytes retained across all pooled capture buffers.
    pub(super) fn approx_heap_bytes(&self) -> usize {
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
            + self
                .scratch_hit_regions
                .capacity()
                .saturating_mul(core::mem::size_of::<HitRegion>())
    }
}

impl PresentBridge {
    /// Pops a recycled uniquely-owned `Arc<Vec<Instance>>` buffer (or allocates a fresh one) with
    /// capacity for at least `min_cap` instances.
    #[inline]
    pub fn take_pooled_instance_arc(&mut self, min_cap: usize) -> Arc<Vec<Instance>> {
        CaptureBufferPool::take_arc(&mut self.capture_pool.free_instance_arcs, min_cap)
    }

    /// Pops a recycled uniquely-owned `Arc<Vec<u32>>` mark buffer (or allocates a fresh one) with
    /// capacity for at least `min_cap` marks.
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

    /// Pops a recycled higher-z overlay occluder vector.
    #[inline]
    pub fn take_pooled_overlay_occluders(&mut self) -> Vec<PresentRect> {
        CaptureBufferPool::take_vec(&mut self.capture_pool.free_overlay_occluders, 0)
    }

    /// Number of recycled `Arc<Vec<Instance>>` buffers currently waiting in the bridge pool.
    #[doc(hidden)]
    #[inline]
    pub fn pooled_instance_arc_count(&self) -> usize {
        self.capture_pool.free_instance_arcs.len()
    }
}
