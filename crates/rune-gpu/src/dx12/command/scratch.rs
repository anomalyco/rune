//! Reusable per-encoder scratch storage and inline single-subresource barrier tracking for DX12.

use std::sync::Arc;

use rune_core::FxHashMap;

use crate::dx12::pipeline::{Dx12BindGroup, Dx12ComputePipeline, Dx12RenderPipeline};
use crate::dx12::upload::{Dx12Buffer, Dx12Texture, Dx12TextureView, UploadSlabPin, UploadSlice};
use crate::win_com::DxWrapper;
use crate::win_com::d3d12::{D3D12_RESOURCE_BARRIER, D3D12_RESOURCE_STATES, ID3D12Resource};

use super::clear::is_combinable_texture_read_state;
use super::init::RecordedLazyInit;
use super::{
    Dx12QuerySet, EncoderPendingMap, PendingBarrier, is_pure_generic_read_state, validate,
};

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

/// Fixed-size inline FIFO ring of recently seen identity keys for zero-allocation dedup.
#[derive(Clone, Copy, Debug)]
pub(super) struct PtrRing<K, const N: usize> {
    entries: [K; N],
    len: u8,
    cursor: u8,
}

impl<K: Copy + Default, const N: usize> Default for PtrRing<K, N> {
    #[inline]
    fn default() -> Self {
        Self::new()
    }
}

impl<K: Copy + Default, const N: usize> PtrRing<K, N> {
    #[inline]
    pub(super) fn new() -> Self {
        const { assert!(N > 0 && N <= u8::MAX as usize) };
        Self { entries: [K::default(); N], len: 0, cursor: 0 }
    }
}

impl<K: Copy + Eq, const N: usize> PtrRing<K, N> {
    #[inline]
    pub(super) fn contains(&self, key: K) -> bool {
        self.entries[..usize::from(self.len)].contains(&key)
    }

    /// Inserts `key` if absent and returns `true`; returns `false` without moving `cursor` on hit.
    #[inline]
    pub(super) fn insert(&mut self, key: K) -> bool {
        if self.contains(key) {
            return false;
        }
        let idx = usize::from(self.cursor);
        self.entries[idx] = key;
        self.cursor = if idx + 1 == N { 0 } else { (idx + 1) as u8 };
        if usize::from(self.len) < N {
            self.len += 1;
        }
        true
    }

    #[inline]
    pub(super) fn clear(&mut self) {
        self.len = 0;
        self.cursor = 0;
    }
}

#[inline]
pub(super) fn push_dedup<K: Copy + Eq, T: Clone, const N: usize>(
    ring: &mut PtrRing<K, N>,
    vec: &mut Vec<T>,
    key: K,
    value: &T,
) {
    if ring.insert(key) {
        vec.push(value.clone());
    }
}

#[inline]
pub(super) fn push_dedup_owned<K: Copy + Eq, T, const N: usize>(
    ring: &mut PtrRing<K, N>,
    vec: &mut Vec<T>,
    key: K,
    value: T,
) {
    if ring.insert(key) {
        vec.push(value);
    }
}

#[inline]
pub(super) fn is_read_only_binding_states(
    mut buffers: impl Iterator<Item = D3D12_RESOURCE_STATES>,
    mut views: impl Iterator<Item = D3D12_RESOURCE_STATES>,
) -> bool {
    buffers.all(is_pure_generic_read_state) && views.all(is_combinable_texture_read_state)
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
    // ABA-safe: every inserted identity stays strongly retained in the matching `Vec` above until
    // `clear()` (or replacement with `Default::default()`), which also clears these rings.
    recent_buffers: PtrRing<usize, 8>,
    recent_textures: PtrRing<usize, 8>,
    recent_views: PtrRing<usize, 8>,
    recent_bind_groups: PtrRing<usize, 8>,
    recent_render_pipelines: PtrRing<(usize, usize), 4>,
    recent_compute_pipelines: PtrRing<(usize, usize), 4>,
}

impl RetainedResources {
    #[inline]
    pub(in crate::dx12) fn retain_buffer(&mut self, buffer: &Dx12Buffer) {
        push_dedup(&mut self.recent_buffers, &mut self.buffers, buffer.identity(), buffer);
    }

    #[inline]
    pub(in crate::dx12) fn retain_texture(&mut self, texture: &Dx12Texture) {
        push_dedup(&mut self.recent_textures, &mut self.textures, texture.identity(), texture);
    }

    #[inline]
    pub(in crate::dx12) fn retain_view_owned(&mut self, view: Dx12TextureView) {
        let key = Arc::as_ptr(&view.inner).addr();
        push_dedup_owned(&mut self.recent_views, &mut self.views, key, view);
    }

    #[inline]
    pub(super) fn retain_bind_group(&mut self, group: &Dx12BindGroup) {
        push_dedup(&mut self.recent_bind_groups, &mut self.bind_groups, group.identity(), group);
    }

    #[inline]
    pub(super) fn retain_render_pipeline(&mut self, pipeline: &Dx12RenderPipeline) {
        let key = (pipeline.raw.as_raw().addr(), pipeline.layout.raw.as_raw().addr());
        push_dedup(&mut self.recent_render_pipelines, &mut self.render_pipelines, key, pipeline);
    }

    #[inline]
    pub(super) fn retain_compute_pipeline(&mut self, pipeline: &Dx12ComputePipeline) {
        let key = (pipeline.raw.as_raw().addr(), pipeline.layout.raw.as_raw().addr());
        push_dedup(&mut self.recent_compute_pipelines, &mut self.compute_pipelines, key, pipeline);
    }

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
            recent_buffers,
            recent_textures,
            recent_views,
            recent_bind_groups,
            recent_render_pipelines,
            recent_compute_pipelines,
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
        recent_buffers.clear();
        recent_textures.clear();
        recent_views.clear();
        recent_bind_groups.clear();
        recent_render_pipelines.clear();
        recent_compute_pipelines.clear();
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
            && self.recent_buffers.len == 0
            && self.recent_textures.len == 0
            && self.recent_views.len == 0
            && self.recent_bind_groups.len == 0
            && self.recent_render_pipelines.len == 0
            && self.recent_compute_pipelines.len == 0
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
    /// Strictly read-only bind groups already validated, retained, and barrier-tracked in the
    /// active render pass (cleared on pass begin/drop, on any non-read-only bind group, and on
    /// `clear()`; stored here so it persists across transient `exports::RenderPass` borrows).
    pub(super) pass_read_only_groups: PtrRing<usize, 8>,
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
            pass_read_only_groups,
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
        pass_read_only_groups.clear();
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

    /// Caches `id` when every resource in `group` is strictly read-only; otherwise clears the
    /// active-pass cache because a writable binding (e.g. UAV) may transition a shared resource.
    #[inline]
    pub(super) fn record_graphics_bind_group(&mut self, id: usize, group: &Dx12BindGroup) {
        let read_only = is_read_only_binding_states(
            group.buffers_to_bind.iter().map(|(_, state)| *state),
            group.views_to_bind.iter().map(|(_, state)| *state),
        );
        if read_only {
            self.pass_read_only_groups.insert(id);
        } else {
            self.pass_read_only_groups.clear();
        }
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
            && self.pass_read_only_groups.len == 0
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
