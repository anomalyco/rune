//! Reusable per-encoder scratch storage and bounded LIFO pool for direct Vulkan.

use core::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use rune_core::FxHashMap;

use crate::vulkan::buffer::{RecordedBufferAccess, UploadSlab, VulkanBuffer};
use crate::vulkan::descriptors::{VulkanBindGroup, VulkanTextureView};
use crate::vulkan::device::framebuffer_cache::VulkanFramebuffer;
use crate::vulkan::device::{ImageAccessState, VulkanTexture};
use crate::vulkan::{lock_unpoison, try_lock_unpoison};
use crate::vulkan::pipeline::{ColorAttachmentKey, VulkanComputePipeline, VulkanRenderPipeline};
use crate::vulkan::query::{QueryStateOp, VulkanQuerySet};
use crate::vulkan::vk_ffi as vk;

/// Maximum retained element capacity per pooled scratch `Vec` after `clear()`.
///
/// Capacities above this ceiling shrink back after a burst frame so idle pooled scratch boxes
/// cannot pin unbounded heap memory while sitting in [`EncoderScratchPool`].
pub(crate) const SCRATCH_VEC_RETAIN_CAP: usize = 1024;
/// Maximum retained capacity per pooled scratch `FxHashMap` after `clear()`.
pub(crate) const SCRATCH_MAP_RETAIN_CAP: usize = 512;
/// Maximum number of idle [`VulkanEncoderScratch`] boxes retained per logical device.
pub(crate) const ENCODER_SCRATCH_POOL_CAP: usize = 8;

#[inline]
pub(crate) fn clear_and_cap_vec<T>(vec: &mut Vec<T>) {
    vec.clear();
    if vec.capacity() > SCRATCH_VEC_RETAIN_CAP {
        vec.shrink_to(SCRATCH_VEC_RETAIN_CAP);
    }
}

#[inline]
fn clear_and_cap_map<K: Eq + core::hash::Hash, V>(map: &mut FxHashMap<K, V>) {
    map.clear();
    if map.capacity() > SCRATCH_MAP_RETAIN_CAP {
        map.shrink_to(0);
    }
}

/// Per-subresource layout transition recorded locally inside an encoder and reconciled at submit
/// time (P1-1).
pub(crate) struct SubresourceTransition {
    pub(crate) texture: VulkanTexture,
    pub(crate) mip: u32,
    pub(crate) layer: u32,
    pub(crate) assumed_initial: ImageAccessState,
    pub(crate) final_state: ImageAccessState,
    pub(crate) first_use_barrier: bool,
    pub(crate) first_use_full_overwrite: bool,
    pub(crate) skip_preamble_fixup: bool,
    pub(crate) required_aspects: vk::ImageAspectFlags,
    pub(crate) final_valid_aspects: Option<vk::ImageAspectFlags>,
}

/// Deferred buffer-map request captured on an encoder and scheduled on successful `Queue::submit`.
pub(crate) type DeferredMapEntry = (
    VulkanBuffer,
    crate::types::MapMode,
    core::ops::Range<u64>,
    Box<dyn FnOnce(Result<(), crate::types::BufferAsyncError>) + Send + Sync + 'static>,
);

/// Local per-`(tex_ptr, mip, layer)` transition tracker map:
/// `(texture, assumed_initial, final_state, first_use_barrier, first_use_full_overwrite, skip_preamble_fixup)`.
pub(crate) type LocalImagesMap = FxHashMap<
    (usize, u32, u32),
    (
        VulkanTexture,
        ImageAccessState,
        ImageAccessState,
        bool,
        bool,
        bool,
    ),
>;

/// Local per-`(tex_ptr, mip, layer)` `(required_on_entry, current_valid)` transient aspects map.
pub(crate) type LocalTransientMap =
    FxHashMap<(usize, u32, u32), (vk::ImageAspectFlags, vk::ImageAspectFlags)>;

/// Local per-`query_set` written-slot bitmap map.
pub(crate) type LocalQueriesMap = FxHashMap<usize, Vec<bool>>;

/// Pending post-pass transition entry `(texture, base_mip, mip_count, base_layer, layer_count)`.
pub(crate) type PostPassTransition = (VulkanTexture, u32, u32, u32, u32);

/// Resources touched by a recorded command buffer; kept alive until `submit()` finishes stamping
/// `last_used_serial` (and then cleared/dropped outside `submit_lock`, zero `Arc` cycle!).
#[derive(Default)]
pub(crate) struct EncoderUses {
    pub(crate) buffers: Vec<VulkanBuffer>,
    pub(crate) buffer_access: FxHashMap<usize, RecordedBufferAccess>,
    pub(crate) has_transfer_writes: bool,
    pub(crate) textures: Vec<VulkanTexture>,
    // Declared and cleared before `views` so framebuffers drop before their attachment views.
    pub(crate) framebuffers: Vec<VulkanFramebuffer>,
    pub(crate) views: Vec<VulkanTextureView>,
    pub(crate) bind_groups: Vec<VulkanBindGroup>,
    pub(crate) render_pipelines: Vec<VulkanRenderPipeline>,
    pub(crate) compute_pipelines: Vec<VulkanComputePipeline>,
    pub(crate) query_sets: Vec<VulkanQuerySet>,
    pub(crate) query_ops: Vec<QueryStateOp>,
    pub(crate) upload_slabs: Vec<Arc<UploadSlab>>,
    pub(crate) image_transitions: Vec<SubresourceTransition>,
    pub(crate) touched_images: Vec<vk::Image>,
    pub(crate) deferred_maps: Vec<DeferredMapEntry>,
    pub(crate) work_done: Vec<Box<dyn FnOnce() + Send + Sync + 'static>>,
    /// Earlier finished primary `VkCommandBuffer`s from the same pool, submitted before `raw`.
    pub(crate) prefix_cbs: Vec<vk::CommandBuffer>,
    /// Set on Mesa Lavapipe after binding a graphics pipeline with zero color targets.
    pub(crate) needs_mrt_cb_split: bool,
    has_raw_vk_cmd: AtomicBool,
}

impl EncoderUses {
    /// Marks that this encoder exposed its raw `VkCommandBuffer` or emitted a raw barrier.
    #[inline]
    pub(crate) fn mark_raw_vk_cmd(&self) {
        self.has_raw_vk_cmd.store(true, Ordering::Release);
    }

    /// Returns `true` if raw Vulkan commands or barriers were recorded into this encoder.
    #[inline]
    #[must_use]
    pub(crate) fn has_raw_vk_cmd(&self) -> bool {
        self.has_raw_vk_cmd.load(Ordering::Acquire)
    }

    pub(crate) fn mark_all_used(&mut self, serial: u64) {
        for b in &self.buffers {
            b.inner.mark_used(serial);
        }
        for entry in self.buffer_access.values_mut() {
            entry.commit(serial);
        }
        for t in &self.textures {
            t.inner.mark_used(serial);
        }
        for fb in &self.framebuffers {
            fb.mark_used(serial);
        }
        for v in &self.views {
            v.inner.mark_used(serial);
        }
        for g in &self.bind_groups {
            g.inner.mark_used(serial);
        }
        for p in &self.render_pipelines {
            p.inner.mark_used(serial);
        }
        for p in &self.compute_pipelines {
            p.inner.mark_used(serial);
        }
        for q in &self.query_sets {
            q.inner.mark_used(serial);
        }
    }

    /// Drops every retained GPU reference, upload slab, transition, and callback while keeping
    /// bounded `Vec` backing capacities for pooled encoder reuse.
    pub(crate) fn clear(&mut self) {
        let Self {
            buffers,
            buffer_access,
            has_transfer_writes,
            textures,
            framebuffers,
            views,
            bind_groups,
            render_pipelines,
            compute_pipelines,
            query_sets,
            query_ops,
            upload_slabs,
            image_transitions,
            touched_images,
            deferred_maps,
            work_done,
            prefix_cbs,
            needs_mrt_cb_split,
            has_raw_vk_cmd,
        } = self;
        clear_and_cap_vec(buffers);
        clear_and_cap_map(buffer_access);
        *has_transfer_writes = false;
        clear_and_cap_vec(textures);
        clear_and_cap_vec(framebuffers);
        clear_and_cap_vec(views);
        clear_and_cap_vec(bind_groups);
        clear_and_cap_vec(render_pipelines);
        clear_and_cap_vec(compute_pipelines);
        clear_and_cap_vec(query_sets);
        clear_and_cap_vec(query_ops);
        clear_and_cap_vec(upload_slabs);
        clear_and_cap_vec(image_transitions);
        clear_and_cap_vec(touched_images);
        clear_and_cap_vec(deferred_maps);
        clear_and_cap_vec(work_done);
        clear_and_cap_vec(prefix_cbs);
        *needs_mrt_cb_split = false;
        *has_raw_vk_cmd.get_mut() = false;
    }

    #[cfg(test)]
    pub(crate) fn is_empty(&self) -> bool {
        self.buffers.is_empty()
            && self.buffer_access.is_empty()
            && !self.has_transfer_writes
            && self.textures.is_empty()
            && self.framebuffers.is_empty()
            && self.views.is_empty()
            && self.bind_groups.is_empty()
            && self.render_pipelines.is_empty()
            && self.compute_pipelines.is_empty()
            && self.query_sets.is_empty()
            && self.query_ops.is_empty()
            && self.upload_slabs.is_empty()
            && self.image_transitions.is_empty()
            && self.touched_images.is_empty()
            && self.deferred_maps.is_empty()
            && self.work_done.is_empty()
            && self.prefix_cbs.is_empty()
            && !self.needs_mrt_cb_split
            && !self.has_raw_vk_cmd()
    }
}

/// Boxed, pooled per-encoder tracking and retention buffers for Vulkan.
///
/// Checked out from [`EncoderScratchPool`] in `VulkanCommandEncoder::new`, handed off to
/// `VulkanCommandBuffer` on `finish()`, and cleared (dropping every retained GPU `Arc` and
/// callback) strictly outside `submit_lock` and outside the scratch-pool mutex before returning to
/// the pool.
#[derive(Default)]
pub(crate) struct VulkanEncoderScratch {
    pub(crate) uses: EncoderUses,
    pub(crate) local_images: LocalImagesMap,
    pub(crate) local_transient: LocalTransientMap,
    pub(crate) local_queries: LocalQueriesMap,
    pub(crate) pending_post_pass_transitions: Vec<PostPassTransition>,
    pub(crate) flush_scratch: Vec<PostPassTransition>,
    pub(crate) pass_color_keys: Vec<Option<ColorAttachmentKey>>,
}

impl VulkanEncoderScratch {
    /// Moves `uses` and encoder-local tracking collections out of `self`, leaving zero-capacity
    /// placeholders inside the pooled `Box` shell without allocating.
    #[inline]
    pub(crate) fn take_fields(
        &mut self,
    ) -> (
        EncoderUses,
        LocalImagesMap,
        LocalTransientMap,
        LocalQueriesMap,
        Vec<PostPassTransition>,
    ) {
        (
            core::mem::take(&mut self.uses),
            core::mem::take(&mut self.local_images),
            core::mem::take(&mut self.local_transient),
            core::mem::take(&mut self.local_queries),
            core::mem::take(&mut self.pending_post_pass_transitions),
        )
    }

    /// Moves encoder-local tracking collections back into `self` without dropping their capacity.
    #[inline]
    pub(crate) fn return_locals(
        &mut self,
        local_images: LocalImagesMap,
        local_transient: LocalTransientMap,
        local_queries: LocalQueriesMap,
        pending_post_pass_transitions: Vec<PostPassTransition>,
    ) {
        self.local_images = local_images;
        self.local_transient = local_transient;
        self.local_queries = local_queries;
        self.pending_post_pass_transitions = pending_post_pass_transitions;
    }

    /// Releases every retained GPU reference, upload slab, callback, and tracking entry while
    /// preserving bounded heap capacities for subsequent reuse.
    ///
    /// Callers MUST invoke this strictly outside `submit_lock` and outside the pool mutex so
    /// dropping retained references can never re-entrantly deadlock retirement.
    pub(crate) fn clear(&mut self) {
        let Self {
            uses,
            local_images,
            local_transient,
            local_queries,
            pending_post_pass_transitions,
            flush_scratch,
            pass_color_keys,
        } = self;
        uses.clear();
        clear_and_cap_map(local_images);
        clear_and_cap_map(local_transient);
        clear_and_cap_map(local_queries);
        clear_and_cap_vec(pending_post_pass_transitions);
        clear_and_cap_vec(flush_scratch);
        clear_and_cap_vec(pass_color_keys);
    }

    #[cfg(test)]
    pub(crate) fn is_empty(&self) -> bool {
        self.uses.is_empty()
            && self.local_images.is_empty()
            && self.local_transient.is_empty()
            && self.local_queries.is_empty()
            && self.pending_post_pass_transitions.is_empty()
            && self.flush_scratch.is_empty()
            && self.pass_color_keys.is_empty()
    }
}

/// Bounded LIFO pool of cleared `Box<VulkanEncoderScratch>` allocations (strict leaf lock).
#[derive(Default)]
pub(crate) struct EncoderScratchPool {
    // `Box` keeps `VulkanCommandEncoder` / `VulkanCommandBuffer` compact (8-byte pointer shell)
    // and avoids copying the full scratch struct into and out of the pool mutex.
    #[allow(clippy::vec_box)]
    items: Mutex<Vec<Box<VulkanEncoderScratch>>>,
}

impl EncoderScratchPool {
    /// Returns a pooled, already-cleared scratch box or allocates a fresh one on miss.
    #[inline]
    pub(crate) fn acquire(&self) -> Box<VulkanEncoderScratch> {
        let pooled = lock_unpoison(&self.items).pop();
        pooled.unwrap_or_default()
    }

    /// Clears `scratch` strictly outside `self.items` mutex (and callers MUST NOT hold
    /// `submit_lock` when `scratch` may drop retained references), then pushes it if below
    /// [`ENCODER_SCRATCH_POOL_CAP`] and drops any overflow outside the mutex.
    pub(crate) fn release(&self, mut scratch: Box<VulkanEncoderScratch>) {
        scratch.clear();
        let overflow = {
            let mut items = lock_unpoison(&self.items);
            if items.len() < ENCODER_SCRATCH_POOL_CAP {
                items.push(scratch);
                None
            } else {
                Some(scratch)
            }
        };
        drop(overflow);
    }

    /// Drains and drops all idle pooled scratch boxes strictly outside `self.items` mutex.
    pub(crate) fn clear(&self) {
        let drained = core::mem::take(&mut *lock_unpoison(&self.items));
        drop(drained);
    }

    /// Drains and drops all idle pooled scratch boxes strictly outside `self.items` without
    /// blocking. Returns `false` when `self.items` is currently held by another thread.
    pub(crate) fn try_clear(&self) -> bool {
        let Some(mut items) = try_lock_unpoison(&self.items) else {
            return false;
        };
        let drained = core::mem::take(&mut *items);
        drop(items);
        drop(drained);
        true
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        lock_unpoison(&self.items).len()
    }
}

#[cfg(test)]
mod tests {
    use core::ptr::from_ref;
    use std::sync::Arc;

    use super::{
        ENCODER_SCRATCH_POOL_CAP, EncoderScratchPool, SCRATCH_MAP_RETAIN_CAP,
        SCRATCH_VEC_RETAIN_CAP, VulkanEncoderScratch, lock_unpoison,
    };

    use crate::vulkan::vk_ffi as vk;

    impl EncoderScratchPool {
        pub(crate) fn with_locked_items_for_test<R>(&self, f: impl FnOnce() -> R) -> R {
            let _guard = lock_unpoison(&self.items);
            f()
        }
    }

    #[test]
    fn encoder_scratch_clear_retains_bounded_capacity_and_drops_refs() {
        fn assert_send<T: Send>() {}
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send::<VulkanEncoderScratch>();
        assert_send::<Box<VulkanEncoderScratch>>();
        assert_send_sync::<EncoderScratchPool>();

        let mut scratch = VulkanEncoderScratch::default();
        assert!(scratch.is_empty());

        let probe = Arc::new(());
        let probe_clone = Arc::clone(&probe);
        scratch.uses.work_done.push(Box::new(move || {
            let _ = &probe_clone;
        }));
        scratch.uses.buffers.reserve(16);
        scratch.uses.textures.reserve(SCRATCH_VEC_RETAIN_CAP * 4);
        scratch.uses.touched_images.push(vk::Image::from_raw(1));
        scratch.uses.mark_raw_vk_cmd();
        scratch.pending_post_pass_transitions.reserve(8);
        scratch.flush_scratch.reserve(SCRATCH_VEC_RETAIN_CAP * 4);
        scratch.local_images.reserve(8);
        scratch.local_transient.insert(
            (1, 0, 0),
            (vk::ImageAspectFlags::COLOR, vk::ImageAspectFlags::COLOR),
        );
        scratch.local_queries.reserve(SCRATCH_MAP_RETAIN_CAP * 4);
        scratch.local_queries.insert(1, vec![true, false]);
        assert_eq!(Arc::strong_count(&probe), 2);

        scratch.clear();
        assert!(scratch.is_empty());
        assert_eq!(Arc::strong_count(&probe), 1);
        assert!(scratch.uses.work_done.capacity() >= 1);
        assert!(scratch.uses.buffers.capacity() >= 16);
        assert!(scratch.uses.buffers.capacity() <= SCRATCH_VEC_RETAIN_CAP);
        assert!(scratch.uses.textures.capacity() <= SCRATCH_VEC_RETAIN_CAP);
        assert!(scratch.uses.touched_images.capacity() >= 1);
        assert!(scratch.pending_post_pass_transitions.capacity() >= 8);
        assert!(scratch.pending_post_pass_transitions.capacity() <= SCRATCH_VEC_RETAIN_CAP);
        assert!(scratch.flush_scratch.capacity() <= SCRATCH_VEC_RETAIN_CAP);
        assert!(scratch.local_images.capacity() >= 8);
        assert!(scratch.local_images.capacity() <= SCRATCH_MAP_RETAIN_CAP);
        assert!(scratch.local_transient.capacity() >= 1);
        assert!(scratch.local_transient.capacity() <= SCRATCH_MAP_RETAIN_CAP);
        assert_eq!(scratch.local_queries.capacity(), 0);
    }

    #[test]
    fn encoder_scratch_pool_reuses_lifo_clears_and_caps_at_eight() {
        let pool = EncoderScratchPool::default();
        assert_eq!(pool.len(), 0);

        let mut first = pool.acquire();
        let first_addr = from_ref(first.as_ref()).addr();
        let probe = Arc::new(());
        let probe_clone = Arc::clone(&probe);
        first.uses.work_done.push(Box::new(move || {
            let _ = &probe_clone;
        }));
        first.uses.buffers.reserve(16);
        first.local_transient.insert(
            (7, 0, 0),
            (vk::ImageAspectFlags::COLOR, vk::ImageAspectFlags::COLOR),
        );
        pool.release(first);
        assert_eq!(Arc::strong_count(&probe), 1);
        assert_eq!(pool.len(), 1);

        let reused = pool.acquire();
        assert_eq!(from_ref(reused.as_ref()).addr(), first_addr);
        assert!(reused.is_empty());
        assert!(reused.uses.buffers.capacity() >= 16);
        assert!(reused.local_transient.capacity() >= 1);
        assert_eq!(pool.len(), 0);

        let mut batch = vec![reused];
        let mut probes = Vec::new();
        for _ in 1..(ENCODER_SCRATCH_POOL_CAP + 4) {
            batch.push(pool.acquire());
        }
        for mut item in batch {
            let p = Arc::new(());
            let pc = Arc::clone(&p);
            item.uses.work_done.push(Box::new(move || {
                let _ = &pc;
            }));
            probes.push(p);
            pool.release(item);
        }
        assert_eq!(pool.len(), ENCODER_SCRATCH_POOL_CAP);
        for p in &probes {
            assert_eq!(Arc::strong_count(p), 1);
        }

        pool.clear();
        assert_eq!(pool.len(), 0);
    }
}
