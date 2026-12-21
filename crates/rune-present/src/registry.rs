//! Resource lifetime fence reference counting ([`FenceTracker`]) and live target generation
//! tracking ([`TargetRegistry`]) shared by [`crate::CommittedScene`] and
//! [`crate::PresentedFrameRing`].

use std::collections::hash_map::Entry;
use std::sync::Arc;

use rune_core::fx::{FxHashMap, FxHashSet};

use super::query::HitRejectReason;
use super::types::{HitRegion, ResourceFence, RetainedLayerId, TargetGeneration, TargetId};

/// Deduplicates resource fence slices into a sorted `Arc<[ResourceFence]>`, reusing the incoming
/// allocation with zero copies when already empty or strictly ascending.
pub(crate) fn dedup_fences(fences: Arc<[ResourceFence]>) -> Arc<[ResourceFence]> {
    if fences.is_empty() || fences.windows(2).all(|w| w[0] < w[1]) {
        return fences;
    }
    let mut out = fences.to_vec();
    rune_core::sort::small_sort_unstable_by(&mut out, |a, b| a < b);
    out.dedup();
    Arc::from(out)
}

/// Reference-counted resource lifetime tracker shared across committed layers and retained
/// [`crate::PresentedFrame`] entries so GPU/atlas resources are only released once the
/// last retained frame referencing them leaves the history ring.
#[derive(Clone, Debug, Default)]
pub struct FenceTracker {
    counts: FxHashMap<ResourceFence, u32>,
}

impl FenceTracker {
    pub fn pin_many(&mut self, fences: &[ResourceFence]) {
        for &fence in fences {
            let entry = self.counts.entry(fence).or_insert(0);
            *entry = entry.saturating_add(1);
        }
    }

    pub fn unpin_many(&mut self, fences: &[ResourceFence], released: &mut Vec<ResourceFence>) {
        for &fence in fences {
            // One probe per fence: decrement in place or remove through the same entry.
            if let Entry::Occupied(mut count) = self.counts.entry(fence) {
                if *count.get() <= 1 {
                    count.remove();
                    released.push(fence);
                } else {
                    *count.get_mut() -= 1;
                }
            }
        }
        if self.counts.is_empty() && self.counts.capacity() > 64 {
            self.counts.shrink_to(16);
        }
    }

    pub fn clear(&mut self, released: &mut Vec<ResourceFence>) {
        for (fence, _) in self.counts.drain() {
            released.push(fence);
        }
        rune_core::sort::small_sort_unstable_by(released, |a, b| a < b);
        released.dedup();
        if self.counts.capacity() > 64 {
            self.counts.shrink_to(16);
        }
    }

    #[inline]
    pub fn active_count(&self) -> usize {
        self.counts.len()
    }

    #[inline]
    pub fn ref_count(&self, fence: ResourceFence) -> u32 {
        self.counts.get(&fence).copied().unwrap_or(0)
    }
}

/// Live generation registry validating that hit targets and layers resolved from historical
/// [`crate::PresentedFrame`]s have not been removed or recycled with a newer generation.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TargetRegistry {
    live_layers: FxHashMap<RetainedLayerId, TargetGeneration>,
    live_targets: FxHashMap<TargetId, TargetGeneration>,
    stationary_targets: FxHashSet<TargetId>,
}

impl TargetRegistry {
    pub fn check_layer(
        &self,
        layer: RetainedLayerId,
        expected: TargetGeneration,
    ) -> Result<(), HitRejectReason> {
        match self.live_layers.get(&layer) {
            Some(&current) if current == expected => Ok(()),
            Some(&current) => Err(HitRejectReason::StaleLayerGeneration {
                layer,
                expected,
                current,
            }),
            None => Err(HitRejectReason::LayerRemoved { layer, expected }),
        }
    }

    pub fn check_target(
        &self,
        target: TargetId,
        expected: TargetGeneration,
    ) -> Result<(), HitRejectReason> {
        match self.live_targets.get(&target) {
            Some(&current) if current == expected => Ok(()),
            Some(&current) => Err(HitRejectReason::StaleTargetGeneration {
                target,
                expected,
                current,
            }),
            None => Err(HitRejectReason::TargetRemoved { target, expected }),
        }
    }

    /// Returns `true` when `(target, expected)` is live and registered with `stationary == true`.
    #[inline]
    pub fn is_target_stationary(&self, target: TargetId, expected: TargetGeneration) -> bool {
        !self.stationary_targets.is_empty()
            && self.live_targets.get(&target) == Some(&expected)
            && self.stationary_targets.contains(&target)
    }

    pub(crate) fn clear(&mut self) {
        self.clear_with_capacity(0, 0, 0);
    }

    pub(crate) fn clear_with_capacity(&mut self, layers: usize, targets: usize, stationary: usize) {
        self.live_layers.clear();
        if self.live_layers.capacity() > 64 && layers <= 16 {
            self.live_layers.shrink_to(16);
        } else {
            self.live_layers.reserve(layers);
        }
        self.live_targets.clear();
        if self.live_targets.capacity() > 64 && targets <= 16 {
            self.live_targets.shrink_to(16);
        } else {
            self.live_targets.reserve(targets);
        }
        self.stationary_targets.clear();
        if self.stationary_targets.capacity() > 64 && stationary <= 16 {
            self.stationary_targets.shrink_to(16);
        } else {
            self.stationary_targets.reserve(stationary);
        }
    }

    pub(crate) fn register_layer(
        &mut self,
        id: RetainedLayerId,
        generation: TargetGeneration,
        hit_regions: &[HitRegion],
    ) {
        self.live_layers.insert(id, generation);
        for region in hit_regions {
            self.live_targets.insert(region.target, region.generation);
            if region.stationary {
                self.stationary_targets.insert(region.target);
            } else if !self.stationary_targets.is_empty() {
                self.stationary_targets.remove(&region.target);
            }
        }
    }

    pub(crate) fn unregister_layer(
        &mut self,
        id: RetainedLayerId,
        generation: TargetGeneration,
        hit_regions: &[HitRegion],
    ) {
        if self.live_layers.get(&id) == Some(&generation) {
            self.live_layers.remove(&id);
        }
        for region in hit_regions {
            if self.live_targets.get(&region.target) == Some(&region.generation) {
                self.live_targets.remove(&region.target);
                if !self.stationary_targets.is_empty() {
                    self.stationary_targets.remove(&region.target);
                }
            }
        }
    }

    pub(crate) fn approx_heap_bytes(&self) -> usize {
        self.live_layers.capacity()
            * (core::mem::size_of::<RetainedLayerId>() + core::mem::size_of::<TargetGeneration>())
            + self.live_targets.capacity()
                * (core::mem::size_of::<TargetId>() + core::mem::size_of::<TargetGeneration>())
            + self.stationary_targets.capacity() * core::mem::size_of::<TargetId>()
    }
}
