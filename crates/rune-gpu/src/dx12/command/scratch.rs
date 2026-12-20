//! Reusable per-encoder scratch storage and inline single-subresource barrier tracking for DX12.

use rune_core::FxHashMap;

use crate::dx12::pipeline::{Dx12BindGroup, Dx12ComputePipeline, Dx12RenderPipeline};
use crate::dx12::upload::{Dx12Buffer, Dx12Texture, Dx12TextureView, UploadSlabPin, UploadSlice};
use crate::win_com::d3d12::{D3D12_RESOURCE_BARRIER, D3D12_RESOURCE_STATES, ID3D12Resource};

use super::init::RecordedLazyInit;
use super::{Dx12QuerySet, EncoderPendingMap, PendingBarrier, validate};

/// Maximum retained element capacity per pooled scratch `Vec` after `clear()`.
///
/// Capacities above this ceiling shrink back after a burst frame so idle pooled scratch boxes
/// cannot pin unbounded heap memory between `CommandPool::trim()` passes.
pub(super) const SCRATCH_VEC_RETAIN_CAP: usize = 1024;
/// Maximum retained capacity per pooled scratch `FxHashMap` after `clear()`.
pub(super) const SCRATCH_MAP_RETAIN_CAP: usize = 512;
/// Minimum retained capacity per barrier scratch `Vec` after `finish_barrier_flush()`.
pub(super) const BARRIER_RETAIN_FLOOR: usize = 64;

#[inline]
fn clear_and_cap_vec<T>(vec: &mut Vec<T>) {
    vec.clear();
    if vec.capacity() > SCRATCH_VEC_RETAIN_CAP {
        vec.shrink_to(SCRATCH_VEC_RETAIN_CAP);
    }
}

#[inline]
fn clear_and_trim_barrier_vec<T>(vec: &mut Vec<T>, used: usize) {
    vec.clear();
    if vec.capacity() > used.saturating_mul(4).max(BARRIER_RETAIN_FLOOR) {
        vec.shrink_to(used.saturating_mul(2).max(BARRIER_RETAIN_FLOOR));
    }
}

#[inline]
fn clear_and_cap_map<K: Eq + core::hash::Hash, V>(map: &mut FxHashMap<K, V>) {
    map.clear();
    if map.capacity() > SCRATCH_MAP_RETAIN_CAP {
        map.shrink_to(0);
    }
}

/// Holds strong references to every GPU dependency referenced by a command buffer until its
/// submission fence completes on the GPU (preventing early `PlacedAllocation`, descriptor heap,
/// sampler-index buffer, PSO, and query heap UAFs).
#[derive(Default)]
pub(crate) struct RetainedResources {
    pub buffers: Vec<Dx12Buffer>,
    pub textures: Vec<Dx12Texture>,
    pub views: Vec<Dx12TextureView>,
    pub bind_groups: Vec<Dx12BindGroup>,
    pub render_pipelines: Vec<Dx12RenderPipeline>,
    pub compute_pipelines: Vec<Dx12ComputePipeline>,
    pub query_sets: Vec<Dx12QuerySet>,
    pub query_writes: Vec<validate::RecordedQueryWrites>,
    pub raw_resources: Vec<ID3D12Resource>,
    pub upload_slices: Vec<UploadSlice>,
    pub upload_slab_pins: Vec<UploadSlabPin>,
}

impl RetainedResources {
    pub(crate) fn commit_query_writes(&self) {
        for writes in &self.query_writes {
            writes.commit();
        }
    }

    /// Drops every retained GPU/COM reference, upload slice/pin, and query write while keeping
    /// bounded `Vec` backing capacities for pooled encoder reuse.
    pub(crate) fn clear(&mut self) {
        let Self {
            buffers,
            textures,
            views,
            bind_groups,
            render_pipelines,
            compute_pipelines,
            query_sets,
            query_writes,
            raw_resources,
            upload_slices,
            upload_slab_pins,
        } = self;
        clear_and_cap_vec(buffers);
        clear_and_cap_vec(textures);
        clear_and_cap_vec(views);
        clear_and_cap_vec(bind_groups);
        clear_and_cap_vec(render_pipelines);
        clear_and_cap_vec(compute_pipelines);
        clear_and_cap_vec(query_sets);
        clear_and_cap_vec(query_writes);
        clear_and_cap_vec(raw_resources);
        clear_and_cap_vec(upload_slices);
        clear_and_cap_vec(upload_slab_pins);
    }

    #[cfg(test)]
    pub(crate) fn is_empty(&self) -> bool {
        self.buffers.is_empty()
            && self.textures.is_empty()
            && self.views.is_empty()
            && self.bind_groups.is_empty()
            && self.render_pipelines.is_empty()
            && self.compute_pipelines.is_empty()
            && self.query_sets.is_empty()
            && self.query_writes.is_empty()
            && self.raw_resources.is_empty()
            && self.upload_slices.is_empty()
            && self.upload_slab_pins.is_empty()
    }
}

/// First-required and final local state pair for one texture subresource within an encoder.
pub(crate) type SubresourceStatePair = (D3D12_RESOURCE_STATES, D3D12_RESOURCE_STATES);

/// Inline storage for a texture's per-subresource local states so single-subresource textures
/// avoid allocating a `Vec` per encoder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum SubStates {
    One(Option<SubresourceStatePair>),
    Many(Vec<Option<SubresourceStatePair>>),
}

impl SubStates {
    /// Creates `sub_count` untouched slots without allocating for `0` or `1` subresources.
    #[inline]
    pub(crate) fn new(sub_count: usize) -> Self {
        match sub_count {
            0 => Self::Many(Vec::new()),
            1 => Self::One(None),
            _ => Self::Many(vec![None; sub_count]),
        }
    }

    #[inline]
    pub(crate) fn len(&self) -> usize {
        match self {
            Self::One(_) => 1,
            Self::Many(v) => v.len(),
        }
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn get(&self, idx: usize) -> Option<Option<SubresourceStatePair>> {
        self.as_slice().get(idx).copied()
    }

    #[inline]
    pub(crate) fn get_mut(&mut self, idx: usize) -> Option<&mut Option<SubresourceStatePair>> {
        self.as_mut_slice().get_mut(idx)
    }

    #[inline]
    pub(crate) fn as_slice(&self) -> &[Option<SubresourceStatePair>] {
        match self {
            Self::One(slot) => core::slice::from_ref(slot),
            Self::Many(v) => v.as_slice(),
        }
    }

    #[inline]
    pub(crate) fn as_mut_slice(&mut self) -> &mut [Option<SubresourceStatePair>] {
        match self {
            Self::One(slot) => core::slice::from_mut(slot),
            Self::Many(v) => v.as_mut_slice(),
        }
    }

    #[inline]
    pub(crate) fn iter(&self) -> core::slice::Iter<'_, Option<SubresourceStatePair>> {
        self.as_slice().iter()
    }
}

/// First-required and final local state of a texture's subresources recorded by one encoder.
pub(crate) struct RecordedTextureStates {
    pub texture: Dx12Texture,
    pub subs: SubStates,
}

/// First-required and final local state of a `DEFAULT` buffer recorded by one encoder, paired
/// with the leading contiguous overwrite span preceding any non-overwrite use.
pub(crate) struct RecordedBufferState {
    pub buffer: Dx12Buffer,
    pub first_needed: D3D12_RESOURCE_STATES,
    pub final_state: D3D12_RESOURCE_STATES,
    pub(super) first_overwrite: Option<(u64, u64)>,
    pub(super) sealed_before_write: bool,
}

/// Boxed, pooled per-encoder tracking and retention buffers.
///
/// Checked out from `CommandPool` when creating an encoder (or preamble/upload command buffer),
/// transferred into `Dx12CommandBuffer` on `finish()`, and cleared (dropping every COM/backbuffer
/// reference) before returning to `CommandPool` when the GPU fence completes or an encoder drops.
#[derive(Default)]
pub(crate) struct Dx12EncoderScratch {
    pub(crate) retained: RetainedResources,
    pub(super) pending_barriers: Vec<PendingBarrier>,
    /// Transient D3D12 barrier batch reused across `flush_pending_barriers` calls; always cleared
    /// immediately after `ResourceBarrier` so no borrowed `ManuallyDrop` COM pointer lingers.
    pub(crate) raw_barriers: Vec<D3D12_RESOURCE_BARRIER>,
    pub(super) local_tex_states: FxHashMap<usize, RecordedTextureStates>,
    pub(super) local_buf_states: FxHashMap<usize, RecordedBufferState>,
    pub(super) local_lazy_init: FxHashMap<usize, RecordedLazyInit>,
    pub(crate) initial_tex_states: Vec<RecordedTextureStates>,
    pub(crate) initial_buf_states: Vec<RecordedBufferState>,
    pub(crate) lazy_init_ops: Vec<RecordedLazyInit>,
    pub(crate) pending_maps: Vec<EncoderPendingMap>,
    pub(crate) pending_work_done: Vec<Box<dyn FnOnce() + Send>>,
}

impl Dx12EncoderScratch {
    /// Releases every retained COM/GPU reference and tracking entry while keeping bounded heap
    /// capacities for subsequent reuse.
    pub(crate) fn clear(&mut self) {
        let Self {
            retained,
            pending_barriers,
            raw_barriers,
            local_tex_states,
            local_buf_states,
            local_lazy_init,
            initial_tex_states,
            initial_buf_states,
            lazy_init_ops,
            pending_maps,
            pending_work_done,
        } = self;
        retained.clear();
        clear_and_cap_vec(pending_barriers);
        clear_and_cap_vec(raw_barriers);
        clear_and_cap_map(local_tex_states);
        clear_and_cap_map(local_buf_states);
        clear_and_cap_map(local_lazy_init);
        clear_and_cap_vec(initial_tex_states);
        clear_and_cap_vec(initial_buf_states);
        clear_and_cap_vec(lazy_init_ops);
        clear_and_cap_vec(pending_maps);
        clear_and_cap_vec(pending_work_done);
    }

    /// Returns the number of queued barriers, clearing and reserving `raw_barriers` when non-zero.
    #[inline]
    pub(super) fn prepare_raw_barriers(&mut self) -> usize {
        let used = self.pending_barriers.len();
        if used != 0 {
            self.raw_barriers.clear();
            self.raw_barriers.reserve(used);
        }
        used
    }

    /// Clears `pending_barriers` and `raw_barriers` after `ResourceBarrier`, trimming either
    /// buffer only after a burst far above `used` and [`BARRIER_RETAIN_FLOOR`].
    #[inline]
    pub(super) fn finish_barrier_flush(&mut self, used: usize) {
        clear_and_trim_barrier_vec(&mut self.pending_barriers, used);
        clear_and_trim_barrier_vec(&mut self.raw_barriers, used);
    }

    /// Drains local per-encoder tracking maps into the submit-time vectors without dropping either
    /// the map tables or the vector backing buffers.
    pub(super) fn finalize_local_states(&mut self) {
        self.initial_tex_states.clear();
        self.initial_tex_states
            .extend(self.local_tex_states.drain().map(|(_, v)| v));
        self.initial_buf_states.clear();
        self.initial_buf_states
            .extend(self.local_buf_states.drain().map(|(_, v)| v));
        self.lazy_init_ops.clear();
        self.lazy_init_ops
            .extend(self.local_lazy_init.drain().map(|(_, v)| v));
    }

    #[cfg(test)]
    pub(crate) fn is_empty(&self) -> bool {
        self.retained.is_empty()
            && self.pending_barriers.is_empty()
            && self.raw_barriers.is_empty()
            && self.local_tex_states.is_empty()
            && self.local_buf_states.is_empty()
            && self.local_lazy_init.is_empty()
            && self.initial_tex_states.is_empty()
            && self.initial_buf_states.is_empty()
            && self.lazy_init_ops.is_empty()
            && self.pending_maps.is_empty()
            && self.pending_work_done.is_empty()
    }
}

#[cfg(test)]
#[path = "scratch_tests.rs"]
mod tests;
