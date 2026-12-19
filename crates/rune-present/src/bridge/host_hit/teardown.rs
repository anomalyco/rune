//! Rest, shutdown, generation pruning, and heap accounting for [`PresentBridge`].

use std::sync::Arc;

use rune_core::time::now;
use rune_paint::Instance;
use rune_core::fx::{FxHashMap, FxHashSet};

use rune_motion::NodeId;

use super::super::latch::used;
use super::super::{
    CapturedLayer, CommittedLayerMeta, Executor, FallbackPose, PendingHostFrame, PresentBridge,
};
use crate::content::RetainedLayerContent;
use crate::types::{HitRegion, ResourceFence, RetainedLayerId, TargetGeneration, TargetId};

/// Maximum retired (non-live) layer IDs retained in `PresentBridge::layer_gens` before pruning.
const MAX_RETIRED_LAYER_GENS: usize = 512;
/// Maximum retired (non-live) target IDs retained in `PresentBridge::target_gens` before pruning.
const MAX_RETIRED_TARGET_GENS: usize = 4_096;

fn drop_empty_vec<T>(v: &mut Vec<T>, cap: usize) {
    if v.is_empty() && v.capacity() > cap {
        *v = Vec::new();
    }
}

fn shrink_vec_to_zero<T>(v: &mut Vec<T>, cap: usize) {
    if v.capacity() > cap {
        v.shrink_to(0);
    }
}

fn shrink_vec_hysteresis<T>(v: &mut Vec<T>, floor: usize) {
    let target = v.len().max(floor);
    if v.capacity() > target.saturating_mul(2) {
        v.shrink_to(target);
    }
}

fn prune_gen_table<K: Eq + core::hash::Hash>(
    table: &mut FxHashMap<K, TargetGeneration>,
    floor: &mut TargetGeneration,
    min_cap_floor: usize,
    mut keep_fn: impl FnMut(&K) -> bool,
) {
    table.retain(|id, generation| {
        let keep = keep_fn(id);
        if !keep {
            floor.0 = floor.0.max(generation.0.saturating_add(1).max(1));
        }
        keep
    });
    let min_cap = (table.len() * 2).max(min_cap_floor);
    if table.capacity() > min_cap.saturating_mul(2).max(min_cap_floor * 4) {
        table.shrink_to(min_cap);
    }
}

impl PresentBridge {
    /// Soft-trims transient pool and staging buffers during active 30 s `TrimUnused` without
    /// disturbing live retained layers, armed pose state, or active presenter springs.
    #[inline]
    pub fn trim_unused(&mut self) {
        if !used() {
            return;
        }
        self.trim_unused_cold();
    }

    #[cold]
    #[inline(never)]
    fn trim_unused_cold(&mut self) {
        self.prev_contents.clear();
        if self.prev_contents.capacity() > 16 {
            self.prev_contents.shrink_to(0);
        }
        self.capture_pool.clear();
        shrink_vec_to_zero(&mut self.frame_captures, 16);
        drop_empty_vec(&mut self.committed_order, 16);
        shrink_vec_to_zero(&mut self.drained_z_slots, 16);
        self.chrome_paint_spans.clear();
        shrink_vec_to_zero(&mut self.chrome_paint_spans, 16);
        if !self.has_base_stream {
            self.invalidate_base_fingerprint();
            if self.base_instances.capacity() > 256 {
                self.base_instances = Vec::new();
            }
            if self.base_overlay_hits.capacity() > 64 {
                self.base_overlay_hits = Vec::new();
            }
        }
        self.shrink_live_instance_buffers();
        self.prune_retired_generations(false);
        self.update_gauge();
    }

    fn shrink_live_instance_buffers(&mut self) {
        if self.open_capture.is_some() {
            return;
        }
        if self.has_base_stream {
            shrink_vec_hysteresis(&mut self.base_instances, 256);
        }
        for content in &mut self.contents {
            if let Some(instances) = Arc::get_mut(&mut content.instances) {
                shrink_vec_hysteresis(instances, 256);
            }
        }
    }

    /// Trims transient buffers during rest; returns `true` when the bridge is completely idle and
    /// holds zero retained layers, pending confirmations, or undrained feedback/fences so
    /// `PaintState::present` can drop back to `None` (joining any background thread cleanly).
    #[inline]
    pub fn rest(&mut self, idle_rest: bool) -> bool {
        if !used() {
            return false;
        }
        self.rest_cold(idle_rest)
    }

    #[cold]
    #[inline(never)]
    fn rest_cold(&mut self, idle_rest: bool) -> bool {
        self.clear_lazy_pose_arm();
        self.reset_pose_to_full_quiet();
        self.prev_contents.clear();
        if self.prev_contents.capacity() > 16 {
            self.prev_contents.shrink_to(0);
        }
        self.capture_pool.clear();
        shrink_vec_to_zero(&mut self.frame_captures, 16);
        drop_empty_vec(&mut self.committed_order, 16);
        shrink_vec_to_zero(&mut self.drained_z_slots, 16);
        self.chrome_paint_spans.clear();
        shrink_vec_to_zero(&mut self.chrome_paint_spans, 16);
        if !self.has_base_stream {
            self.invalidate_base_fingerprint();
            if self.base_instances.capacity() > 256 {
                self.base_instances = Vec::new();
            }
            if self.base_overlay_hits.capacity() > 64 {
                self.base_overlay_hits = Vec::new();
            }
        }
        drop_empty_vec(&mut self.base_surface_offsets, 32);
        drop_empty_vec(&mut self.base_shader_offsets, 32);
        drop_empty_vec(&mut self.base_mask_offsets, 32);
        drop_empty_vec(&mut self.spliced_captures, 32);
        if self.last_fallback_poses.is_empty() && self.last_fallback_poses.capacity() > 16 {
            self.last_fallback_poses.shrink_to(0);
        }
        self.prune_retired_generations(true);
        // Tear down the background executor and release the bridge once all retained layers have
        // unmounted, settled, and unpinned all fences — even if the app never polled feedback.
        if idle_rest
            && self.contents.is_empty()
            && self.last_fallback_poses.is_empty()
            && !self.is_animating()
            && !self.has_pending_confirmations()
            && self.active_fence_count() == 0
        {
            self.manual_active = false;
            self.local_feedback.clear();
            self.shutdown_cold();
            return true;
        }
        if idle_rest {
            self.shrink_live_instance_buffers();
        }
        self.update_gauge();
        false
    }

    /// Shuts down the active executor, joining any native presenter thread cleanly.
    #[inline]
    pub fn shutdown(&mut self) {
        if !used() {
            return;
        }
        self.shutdown_cold();
    }

    #[cold]
    #[inline(never)]
    pub(in super::super) fn shutdown_cold(&mut self) {
        #[cfg(not(target_arch = "wasm32"))]
        self.set_frame_hook(None);
        self.shutdown_executor_only();
        self.pending_present.clear();
        self.has_confirmed_frame = false;
        self.open_capture = None;
        self.frame_captures.clear();
        self.drained_z_slots.clear();
        self.chrome_paint_spans.clear();
        self.contents.clear();
        self.prev_contents.clear();
        self.capture_pool.clear();
        self.base_instances = Vec::new();
        self.base_marks = None;
        self.base_overlay_hits = Vec::new();
        self.spliced_captures.clear();
        self.last_fallback_poses.clear();
        self.committed.clear();
        self.committed_order.clear();
        self.prune_retired_generations(true);
        self.clear_lazy_pose_arm();
        self.reset_pose_to_full_quiet();
        self.has_base_stream = false;
        self.saved_base_fingerprint = None;
        self.prev_base_fingerprint = None;
        self.saved_composited_valid = false;
        self.pose_baseline_diverged = false;
        self.saved_composited_lens = None;
        self.last_composited_frame_id = None;
        self.last_target_stamped_frame_id = None;
        self.glyph_pages = 0;
        self.gauge.set(0);
    }

    /// Prunes retired layer/target generation entries that are neither live nor tracked on the
    /// fallback path while advancing `layer_gen_floor` / `target_gen_floor` past every pruned
    /// generation so re-inserted IDs never collide with stale `PresentedFrame` history entries.
    pub(in super::super) fn prune_retired_generations(&mut self, force: bool) {
        let live_layers = self.committed.len() + self.last_fallback_poses.len();
        if force || self.layer_gens.len() > live_layers.saturating_add(MAX_RETIRED_LAYER_GENS) {
            let (committed, fallbacks) = (&self.committed, &self.last_fallback_poses);
            prune_gen_table(&mut self.layer_gens, &mut self.layer_gen_floor, 16, |id| {
                committed.contains_key(id) || fallbacks.contains_key(id)
            });
        }

        let live_target_count: usize = self.committed.values().map(|m| m.hit_regions.len()).sum();
        if force
            || self.target_gens.len() > live_target_count.saturating_add(MAX_RETIRED_TARGET_GENS)
        {
            let mut live_targets =
                FxHashSet::with_capacity_and_hasher(live_target_count, Default::default());
            live_targets.extend(
                self.committed
                    .values()
                    .flat_map(|m| m.hit_regions.iter().map(|r| r.target))
                    .chain(
                        self.contents
                            .iter()
                            .flat_map(|c| c.targets.iter().map(|t| t.target)),
                    ),
            );
            prune_gen_table(
                &mut self.target_gens,
                &mut self.target_gen_floor,
                64,
                |id| live_targets.contains(id),
            );
        }
    }

    #[doc(hidden)]
    #[inline]
    pub fn gen_table_lens(&self) -> (usize, usize) {
        if !used() {
            return (0, 0);
        }
        (self.layer_gens.len(), self.target_gens.len())
    }

    pub(in super::super) fn shutdown_executor_only(&mut self) {
        dispatch_exec!(&mut self.executor, p => p.shutdown());
    }

    /// Approximate Rust heap bytes held directly by this bridge.
    #[inline]
    pub fn approx_heap_bytes(&self) -> usize {
        if !used() {
            return 0;
        }
        self.approx_heap_bytes_cold()
    }

    #[cold]
    #[inline(never)]
    fn approx_heap_bytes_cold(&self) -> usize {
        let contents: usize = self
            .contents
            .iter()
            .map(RetainedLayerContent::approx_heap_bytes)
            .sum();
        let prev: usize = self
            .prev_contents
            .values()
            .map(RetainedLayerContent::approx_heap_bytes)
            .sum();
        use core::mem::size_of;
        let committed: usize = self
            .committed
            .capacity()
            .saturating_mul(size_of::<(RetainedLayerId, CommittedLayerMeta)>())
            + self
                .committed
                .values()
                .map(|m| {
                    // Shared `Arc<[T]>` buffers live in `CommittedScene`'s `SCENE_GAUGE`; only
                    // charge here when uniquely owned by the bridge so gauges never double-count.
                    let hit_bytes = if Arc::strong_count(&m.hit_regions) == 1 {
                        m.hit_regions.len().saturating_mul(size_of::<HitRegion>())
                    } else {
                        0
                    };
                    let fence_bytes = if Arc::strong_count(&m.resource_fences) == 1 {
                        m.resource_fences
                            .len()
                            .saturating_mul(size_of::<ResourceFence>())
                    } else {
                        0
                    };
                    hit_bytes.saturating_add(fence_bytes)
                })
                .sum::<usize>();
        let base = self.base_instances.capacity() * size_of::<Instance>()
            + self.base_marks.as_ref().map_or(0, |m| m.capacity() * 4)
            + self.base_overlay_hits.capacity() * size_of::<[f32; 4]>();
        let offset_caps = self.base_surface_offsets.capacity()
            + self.base_shader_offsets.capacity()
            + self.base_mask_offsets.capacity();
        let aux = offset_caps * 4
            + self.frame_captures.capacity() * size_of::<CapturedLayer>()
            + self.committed_order.capacity() * size_of::<RetainedLayerId>()
            + self.last_fallback_poses.capacity() * size_of::<(RetainedLayerId, FallbackPose)>()
            + self.chrome_paint_spans.capacity() * size_of::<(NodeId, u32, u32, bool)>()
            + self.spliced_captures.capacity() * size_of::<(usize, usize, usize, usize)>()
            + self.pending_present.capacity() * size_of::<PendingHostFrame>()
            + self.layer_gens.capacity() * size_of::<(RetainedLayerId, TargetGeneration)>()
            + self.target_gens.capacity() * size_of::<(TargetId, TargetGeneration)>();
        contents + prev + committed + base + aux + self.capture_pool.approx_heap_bytes()
    }

    pub(in super::super) fn update_gauge(&mut self) {
        if procwatch::gauges_enabled() {
            self.gauge.set(self.approx_heap_bytes());
        }
    }

    /// Current wall clock seconds relative to `epoch` when not running under a virtual clock.
    #[inline]
    pub fn wall_now_s(&self) -> f64 {
        if !used() {
            return 0.0;
        }
        now().saturating_duration_since(self.epoch).as_secs_f64()
    }
}
