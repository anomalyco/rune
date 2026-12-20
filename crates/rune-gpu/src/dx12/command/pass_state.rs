//! Per-pass deferred root-signature, bind-group, immediate-constant, special-constant, and
//! vertex-buffer state for direct DX12 render and compute passes (mirroring `vulkan::pass_state`).
//!
//! WebGPU permits calling `set_bind_group`, `set_vertex_buffer`, and `set_immediates` before
//! `set_pipeline` and retaining bind groups across pipeline switches whose layouts differ in
//! group count. In D3D12, `SetGraphicsRootSignature` / `SetComputeRootSignature` invalidates all
//! root arguments, and `IASetVertexBuffers` requires the active pipeline's `StrideInBytes`.
//!
//! Storing staged state on `Dx12CommandEncoder` (never on transient `Dx12RenderPass` /
//! `Dx12ComputePass` wrappers constructed and forgotten per call by `dx12::exports`) lets every
//! setter record state without emitting D3D12 calls, then lazily validates and flushes dirty state
//! immediately before each draw or dispatch.

use std::sync::Arc;

use crate::win_com::{
    D3D_PRIMITIVE_TOPOLOGY, D3D12_CONSTANT_BUFFER_DATA_PLACEMENT_ALIGNMENT, DxWrapper,
};

use crate::dx12::Dx12Error;
use crate::dx12::pipeline::{
    BindGroupRootInfo, Dx12BindGroup, Dx12ComputePipeline, Dx12RenderPipeline, DynamicBufferEntry,
    MAX_BIND_GROUPS,
};

/// Maximum input-assembler vertex buffer slots (`D3D12_IA_VERTEX_INPUT_RESOURCE_SLOT_COUNT`).
pub(crate) const MAX_VERTEX_BUFFERS: usize = 32;

/// Required byte alignment for D3D12 root constant buffer views (256 bytes).
pub(crate) const DYNAMIC_CBV_ALIGNMENT: u64 =
    D3D12_CONSTANT_BUFFER_DATA_PLACEMENT_ALIGNMENT as u64;

/// Required byte alignment for D3D12 raw byte-address dynamic storage buffer offsets.
const DYNAMIC_STORAGE_ALIGNMENT: u64 = 4;

/// Inline dynamic-offset capacity before spilling to a heap `Vec<u32>`.
const INLINE_DYNAMIC_OFFSETS: usize = 8;

/// D3D12 root signatures cap total root parameter storage at 64 32-bit DWORDs (256 bytes).
const MAX_IMMEDIATE_DWORDS: usize = 64;

/// Bitmask covering every bind group slot (`0..MAX_BIND_GROUPS`).
const ALL_GROUPS_MASK: u32 = (1u32 << MAX_BIND_GROUPS) - 1;

/// Dynamic buffer byte offsets stored inline for common counts (up to 8).
#[derive(Clone, Debug)]
enum DynamicOffsets {
    Inline { buf: [u32; INLINE_DYNAMIC_OFFSETS], len: u8 },
    Heap(Vec<u32>),
}

impl DynamicOffsets {
    fn from_slice(offsets: &[u32]) -> Self {
        if offsets.len() <= INLINE_DYNAMIC_OFFSETS {
            let mut buf = [0u32; INLINE_DYNAMIC_OFFSETS];
            buf[..offsets.len()].copy_from_slice(offsets);
            Self::Inline { buf, len: offsets.len() as u8 }
        } else {
            Self::Heap(offsets.to_vec())
        }
    }

    #[inline]
    fn as_slice(&self) -> &[u32] {
        match self {
            Self::Inline { buf, len } => &buf[..usize::from(*len)],
            Self::Heap(vec) => vec.as_slice(),
        }
    }
}

/// One staged bind group plus its declaration-order dynamic offsets.
#[derive(Clone)]
pub(crate) struct BoundDx12Group<G> {
    pub(crate) group: G,
    dynamic_offsets: DynamicOffsets,
}

#[derive(Clone)]
enum GroupSlot<G> {
    Empty,
    Invalid,
    Bound(BoundDx12Group<G>),
}

/// One staged vertex buffer binding and the stride last emitted to `IASetVertexBuffers`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PendingVertexBuffer {
    pub(crate) gpu_va: u64,
    pub(crate) size: u32,
    pub(crate) applied_stride: Option<u32>,
}

/// Bind-group handle abstraction enabling deterministic state-machine tests without a D3D12 device.
pub(crate) trait Dx12GroupRef: Clone {
    fn identity(&self) -> usize;
    fn view_table_gpu(&self) -> Option<u64>;
    fn dynamic_buffers(&self) -> &[DynamicBufferEntry];
}

/// Pipeline handle abstraction for root-signature, PSO, and layout-compatibility queries.
pub(crate) trait Dx12PipelineRef: Clone {
    type Group: Dx12GroupRef;
    fn signature_ptr(&self) -> usize;
    fn pso_ptr(&self) -> usize;
    fn bind_group_info(&self, slot: usize) -> Option<BindGroupRootInfo>;
    fn is_group_compatible(&self, slot: usize, group: &Self::Group) -> bool;
    fn immediates_root(&self) -> Option<(u32, u32)>;
    fn sampler_heap_root(&self) -> Option<u32>;
    fn special_constants_root(&self) -> u32;
    fn same_layout(&self, _other: &Self) -> bool { false }
}

/// Graphics-specific pipeline metadata required when flushing before a draw call.
pub(crate) trait Dx12GraphicsPipelineRef: Dx12PipelineRef {
    type Topology: Copy + Eq;
    fn topology(&self) -> Self::Topology;
    fn vertex_strides(&self) -> &[u32];
    fn required_vertex_slots(&self) -> u32 {
        let len = self.vertex_strides().len().min(MAX_VERTEX_BUFFERS);
        if len == 0 { 0 } else { u32::MAX >> (MAX_VERTEX_BUFFERS - len) }
    }
}

/// Command emitter invoked when flushing dirty root-signature and bind-group state.
pub(crate) trait RootCommandSink<P, G> {
    fn set_root_signature(&mut self, pipeline: &P);
    fn set_pipeline_state(&mut self, pipeline: &P);
    fn set_sampler_heap(&mut self, root_index: u32);
    fn prepare_bind_group(&mut self, group: &G) -> Result<(), Dx12Error>;
    fn flush_barriers(&mut self);
    fn set_descriptor_table(&mut self, root_index: u32, gpu_ptr: u64);
    fn set_root_cbv(&mut self, root_index: u32, gpu_va: u64);
    fn set_root_constants(&mut self, root_index: u32, dest_offset_dwords: u32, values: &[u32]);
}

/// Graphics command emitter extending [`RootCommandSink`] with IA topology and vertex buffers.
pub(crate) trait GraphicsCommandSink<P: Dx12GraphicsPipelineRef, G>:
    RootCommandSink<P, G>
{
    fn set_primitive_topology(&mut self, topology: P::Topology);
    fn set_vertex_buffer(&mut self, slot: u32, gpu_va: u64, size: u32, stride: u32);
}

impl Dx12GroupRef for Dx12BindGroup {
    #[inline] fn identity(&self) -> usize { Dx12BindGroup::identity(self) }
    #[inline] fn view_table_gpu(&self) -> Option<u64> { self.view_table.map(|h| h.gpu.ptr) }
    #[inline] fn dynamic_buffers(&self) -> &[DynamicBufferEntry] { &self.dynamic_buffers }
}

macro_rules! impl_dx12_pipeline_ref {
    ($ty:ty) => {
        impl Dx12PipelineRef for $ty {
            type Group = Dx12BindGroup;
            #[inline] fn signature_ptr(&self) -> usize { self.layout.raw.as_raw().addr() }
            #[inline] fn pso_ptr(&self) -> usize { self.raw.as_raw().addr() }
            #[inline] fn bind_group_info(&self, slot: usize) -> Option<BindGroupRootInfo> {
                self.layout.bind_groups.get(slot).copied().flatten()
            }
            #[inline] fn is_group_compatible(&self, slot: usize, group: &Dx12BindGroup) -> bool {
                self.layout
                    .group_layouts
                    .get(slot)
                    .and_then(Option::as_ref)
                    .is_some_and(|expected| {
                        Arc::ptr_eq(expected, &group.layout_sig)
                            || expected.as_ref() == group.layout_sig.as_ref()
                    })
            }
            #[inline] fn immediates_root(&self) -> Option<(u32, u32)> { self.layout.immediates_root }
            #[inline] fn sampler_heap_root(&self) -> Option<u32> { self.layout.sampler_heap_root }
            #[inline] fn special_constants_root(&self) -> u32 { self.layout.special_constants_root }
            #[inline] fn same_layout(&self, other: &Self) -> bool { Arc::ptr_eq(&self.layout, &other.layout) }
        }
    };
}

impl_dx12_pipeline_ref!(Dx12RenderPipeline);
impl_dx12_pipeline_ref!(Dx12ComputePipeline);

impl Dx12GraphicsPipelineRef for Dx12RenderPipeline {
    type Topology = D3D_PRIMITIVE_TOPOLOGY;
    #[inline] fn topology(&self) -> D3D_PRIMITIVE_TOPOLOGY { self.topology }
    #[inline] fn vertex_strides(&self) -> &[u32] { &self.vertex_strides }
    #[inline] fn required_vertex_slots(&self) -> u32 { self.required_vertex_slots }
}

fn bind_group_slot(index: u32) -> Result<usize, Dx12Error> {
    usize::try_from(index)
        .ok()
        .filter(|&i| i < MAX_BIND_GROUPS)
        .ok_or_else(|| Dx12Error::InvalidArgument(format!("bind group index {index} out of range")))
}

/// Validates count, D3D12 256-byte CBV / 4-byte storage alignment, and buffer bounds for every
/// dynamic offset before staging or emitting root arguments.
pub(crate) fn validate_dynamic_offsets(
    entries: &[DynamicBufferEntry],
    dynamic_offsets: &[u32],
) -> Result<(), Dx12Error> {
    if dynamic_offsets.len() != entries.len() {
        return Err(Dx12Error::InvalidArgument(format!(
            "dynamic_offsets len {} != bind group dynamic buffer count {}",
            dynamic_offsets.len(),
            entries.len()
        )));
    }
    for (entry, &dyn_off) in entries.iter().zip(dynamic_offsets.iter()) {
        let off = u64::from(dyn_off);
        match *entry {
            DynamicBufferEntry::Uniform { base_va, base_offset, bound_size, buffer_size } => {
                if off % DYNAMIC_CBV_ALIGNMENT != 0
                    || base_offset % DYNAMIC_CBV_ALIGNMENT != 0
                    || base_va % DYNAMIC_CBV_ALIGNMENT != 0
                {
                    return Err(Dx12Error::InvalidArgument(
                        "dynamic uniform buffer offset must be 256-byte aligned".into(),
                    ));
                }
                if base_va.checked_add(off).is_none() {
                    return Err(Dx12Error::InvalidArgument(
                        "dynamic uniform buffer GPU address overflow".into(),
                    ));
                }
                let Some(effective) = base_offset.checked_add(off) else {
                    return Err(Dx12Error::InvalidArgument(
                        "dynamic uniform buffer offset overflow".into(),
                    ));
                };
                if effective.checked_add(bound_size.max(1)).is_none_or(|end| end > buffer_size) {
                    return Err(Dx12Error::InvalidArgument(
                        "dynamic uniform buffer offset plus bound size exceeds buffer size".into(),
                    ));
                }
            }
            DynamicBufferEntry::Storage { base_offset, bound_size, buffer_size } => {
                if off % DYNAMIC_STORAGE_ALIGNMENT != 0 || base_offset % DYNAMIC_STORAGE_ALIGNMENT != 0 {
                    return Err(Dx12Error::InvalidArgument(
                        "dynamic storage buffer offset must be 4-byte aligned".into(),
                    ));
                }
                let Some(effective) = base_offset.checked_add(off) else {
                    return Err(Dx12Error::InvalidArgument(
                        "dynamic storage buffer offset overflow".into(),
                    ));
                };
                if effective.checked_add(bound_size.max(1)).is_none_or(|end| end > buffer_size) {
                    return Err(Dx12Error::InvalidArgument(
                        "dynamic storage buffer offset plus bound size exceeds buffer size".into(),
                    ));
                }
            }
        }
    }
    Ok(())
}

fn validate_group_against_info<P: Dx12PipelineRef>(
    pipeline: &P,
    slot: usize,
    group: &P::Group,
    info: BindGroupRootInfo,
) -> Result<(), Dx12Error> {
    if !pipeline.is_group_compatible(slot, group) {
        return Err(Dx12Error::InvalidArgument(format!(
            "bind group at slot {slot} is incompatible with active pipeline layout"
        )));
    }
    if info.view_table_root_index.is_some() && group.view_table_gpu().is_none() {
        return Err(Dx12Error::InvalidArgument(format!(
            "bind group at slot {slot} is missing required descriptor table"
        )));
    }
    // Dynamic offsets are already validated when staging in `set_bind_group`.
    let dyn_bufs = group.dynamic_buffers();
    let (mut ubo_count, mut storage_count) = (0u32, 0u32);
    for entry in dyn_bufs {
        match *entry {
            DynamicBufferEntry::Uniform { .. } => ubo_count += 1,
            DynamicBufferEntry::Storage { .. } => storage_count += 1,
        }
    }
    if ubo_count != info.dynamic_uniform_count {
        return Err(Dx12Error::InvalidArgument(format!(
            "bind group at slot {slot} dynamic uniform count {ubo_count} != layout {}",
            info.dynamic_uniform_count
        )));
    }
    let expected_storage = info.dynamic_storage_offsets_root.map_or(0, |(_, n)| n);
    if storage_count != expected_storage {
        return Err(Dx12Error::InvalidArgument(format!(
            "bind group at slot {slot} dynamic storage count {storage_count} != layout {expected_storage}"
        )));
    }
    Ok(())
}

fn validate_state<P: Dx12PipelineRef>(
    pipeline: &P,
    groups: &[GroupSlot<P::Group>; MAX_BIND_GROUPS],
    validated_groups: u32,
) -> Result<u32, Dx12Error> {
    let mut next = validated_groups;
    for (slot, entry) in groups.iter().enumerate() {
        let bit = 1u32 << slot;
        if (next & bit) != 0 { continue; }
        let Some(info) = pipeline.bind_group_info(slot) else { next |= bit; continue; };
        match entry {
            GroupSlot::Empty => {
                return Err(Dx12Error::InvalidArgument(format!("missing bind group for slot {slot}")));
            }
            GroupSlot::Invalid => {
                return Err(Dx12Error::InvalidArgument(format!("invalid bind group bound for slot {slot}")));
            }
            GroupSlot::Bound(b) => validate_group_against_info(pipeline, slot, &b.group, info)?,
        }
        next |= bit;
    }
    Ok(next)
}

fn emit_bind_group<P, G, S>(group: &G, dynamic_offsets: &[u32], info: BindGroupRootInfo, sink: &mut S)
where
    G: Dx12GroupRef,
    S: RootCommandSink<P, G>,
{
    if let (Some(root_idx), Some(gpu_ptr)) = (info.view_table_root_index, group.view_table_gpu()) {
        sink.set_descriptor_table(root_idx, gpu_ptr);
    }
    let mut dyn_ubo_slot = 0u32;
    let mut inline_storage = [0u32; INLINE_DYNAMIC_OFFSETS];
    let mut storage_len = 0usize;
    let mut heap_storage: Vec<u32> = Vec::new();
    for (entry, &off) in group.dynamic_buffers().iter().zip(dynamic_offsets.iter()) {
        match *entry {
            DynamicBufferEntry::Uniform { base_va, .. } => {
                sink.set_root_cbv(info.dynamic_uniform_base_root + dyn_ubo_slot, base_va + u64::from(off));
                dyn_ubo_slot += 1;
            }
            DynamicBufferEntry::Storage { .. }
                if storage_len < INLINE_DYNAMIC_OFFSETS && heap_storage.is_empty() =>
            {
                inline_storage[storage_len] = off;
                storage_len += 1;
            }
            DynamicBufferEntry::Storage { .. } => {
                if heap_storage.is_empty() {
                    heap_storage.extend_from_slice(&inline_storage[..storage_len]);
                }
                heap_storage.push(off);
            }
        }
    }
    if let Some((root_idx, _)) = info.dynamic_storage_offsets_root {
        let storage = if heap_storage.is_empty() { &inline_storage[..storage_len] } else { &heap_storage };
        if !storage.is_empty() {
            sink.set_root_constants(root_idx, 0, storage);
        }
    }
}

/// Deferred root-signature, PSO, bind-group, immediate-constant, and special-constant pass state.
///
/// Used directly for compute passes ([`Dx12ComputePassState`]) and embedded inside
/// [`GraphicsPassState`] ([`Dx12GraphicsPassState`]).
pub(crate) struct PassBindState<P, G> {
    pipeline: Option<P>,
    signature_ptr: usize,
    applied_pso_ptr: usize,
    groups: [GroupSlot<G>; MAX_BIND_GROUPS],
    dirty_groups: u32,
    validated_groups: u32,
    immediates: Vec<u32>,
    immediates_dirty: bool,
    immediates_flushed: bool,
    immediates_cleared: bool,
    special_constants: Option<[u32; 3]>,
    special_dirty: bool,
}

/// Deferred compute-pass state.
#[cfg(test)]
pub(crate) type ComputePassState<P, G> = PassBindState<P, G>;

/// Concrete direct-DX12 compute pass state stored on [`super::Dx12CommandEncoder`].
pub(crate) type Dx12ComputePassState = PassBindState<Dx12ComputePipeline, Dx12BindGroup>;

impl<P, G> Default for PassBindState<P, G> {
    fn default() -> Self { Self::new() }
}

impl<P, G> PassBindState<P, G> {
    pub(crate) fn new() -> Self {
        Self {
            pipeline: None,
            signature_ptr: 0,
            applied_pso_ptr: 0,
            groups: core::array::from_fn(|_| GroupSlot::Empty),
            dirty_groups: 0,
            validated_groups: 0,
            immediates: Vec::new(),
            immediates_dirty: false,
            immediates_flushed: false,
            immediates_cleared: false,
            special_constants: None,
            special_dirty: false,
        }
    }

    pub(crate) fn reset(&mut self) {
        self.pipeline = None;
        self.signature_ptr = 0;
        self.applied_pso_ptr = 0;
        for slot in &mut self.groups {
            *slot = GroupSlot::Empty;
        }
        self.dirty_groups = 0;
        self.validated_groups = 0;
        self.immediates.clear();
        self.immediates_dirty = false;
        if self.immediates_flushed {
            self.immediates_cleared = true;
            self.immediates_flushed = false;
        }
        self.special_constants = None;
        self.special_dirty = false;
    }

    pub(crate) fn set_pipeline(&mut self, pipeline: &P) where P: Dx12PipelineRef {
        // Compare while `self.pipeline` still retains the prior `Arc<Dx12PipelineLayout>` (zero ABA).
        if !self.pipeline.as_ref().is_some_and(|prev| prev.same_layout(pipeline)) {
            self.validated_groups = 0;
        }
        self.pipeline = Some(pipeline.clone());
    }

    pub(crate) fn clear_pipeline(&mut self) { self.pipeline = None; self.validated_groups = 0; }

    #[cfg(test)]
    pub(crate) fn active_pipeline(&self) -> Option<&P> { self.pipeline.as_ref() }

    #[cfg(test)]
    pub(crate) fn validated_groups(&self) -> u32 { self.validated_groups }

    pub(crate) fn set_bind_group(&mut self, index: u32, group: &G, dynamic_offsets: &[u32]) -> Result<(), Dx12Error>
    where
        G: Dx12GroupRef,
    {
        let slot = bind_group_slot(index)?;
        validate_dynamic_offsets(group.dynamic_buffers(), dynamic_offsets)?;
        let unchanged = matches!(
            &self.groups[slot],
            GroupSlot::Bound(existing)
                if existing.group.identity() == group.identity()
                    && existing.dynamic_offsets.as_slice() == dynamic_offsets
        );
        if unchanged {
            return Ok(());
        }
        self.groups[slot] = GroupSlot::Bound(BoundDx12Group {
            group: group.clone(),
            dynamic_offsets: DynamicOffsets::from_slice(dynamic_offsets),
        });
        self.dirty_groups |= 1u32 << slot;
        self.validated_groups &= !(1u32 << slot);
        Ok(())
    }

    pub(crate) fn clear_bind_group(&mut self, index: u32, dynamic_offsets: &[u32]) -> Result<(), Dx12Error> {
        let slot = bind_group_slot(index)?;
        if !dynamic_offsets.is_empty() {
            return Err(Dx12Error::InvalidArgument(
                "dynamic_offsets must be empty when unbinding a bind group".into(),
            ));
        }
        self.groups[slot] = GroupSlot::Empty;
        self.dirty_groups |= 1u32 << slot;
        self.validated_groups &= !(1u32 << slot);
        Ok(())
    }

    pub(crate) fn poison_bind_group(&mut self, index: u32) -> Result<(), Dx12Error> {
        let slot = bind_group_slot(index)?;
        self.groups[slot] = GroupSlot::Invalid;
        self.dirty_groups |= 1u32 << slot;
        self.validated_groups &= !(1u32 << slot);
        Ok(())
    }

    pub(crate) fn try_set_immediates(&mut self, offset: u32, data: &[u8]) -> Result<(), Dx12Error> {
        let align = crate::types::IMMEDIATE_DATA_ALIGNMENT;
        if offset % align != 0 || data.len() % (align as usize) != 0 {
            return Err(Dx12Error::InvalidArgument(format!(
                "set_immediates offset ({offset}) and length ({}) must be {align}-byte aligned",
                data.len()
            )));
        }
        let max_bytes = MAX_IMMEDIATE_DWORDS * 4;
        if (offset as usize).checked_add(data.len()).is_none_or(|end| end > max_bytes) {
            return Err(Dx12Error::InvalidArgument(format!(
                "set_immediates range {offset}..+{} exceeds maximum {max_bytes} bytes",
                data.len()
            )));
        }
        let count = data.len() / 4;
        if count == 0 {
            return Ok(());
        }
        let start = (offset / 4) as usize;
        let end = start + count;
        if self.immediates.len() < end {
            self.immediates.resize(end, 0);
        }
        for (dst, chunk) in self.immediates[start..end].iter_mut().zip(data.chunks_exact(4)) {
            *dst = u32::from_ne_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
        }
        self.immediates_dirty = true;
        Ok(())
    }

    pub(crate) fn validate_ready(&self) -> Result<(), Dx12Error>
    where
        P: Dx12PipelineRef<Group = G>,
        G: Dx12GroupRef,
    {
        let Some(pipeline) = self.pipeline.as_ref() else {
            return Err(Dx12Error::InvalidArgument("pipeline must be bound before draw or dispatch".into()));
        };
        if self.validated_groups != ALL_GROUPS_MASK {
            validate_state(pipeline, &self.groups, self.validated_groups)?;
        }
        Ok(())
    }

    fn ensure_validated(&mut self) -> Result<(), Dx12Error> where P: Dx12PipelineRef<Group = G>, G: Dx12GroupRef {
        let Some(pipeline) = self.pipeline.as_ref() else {
            return Err(Dx12Error::InvalidArgument("pipeline must be bound before draw or dispatch".into()));
        };
        if self.validated_groups != ALL_GROUPS_MASK {
            self.validated_groups = validate_state(pipeline, &self.groups, self.validated_groups)?;
        }
        Ok(())
    }

    pub(crate) fn flush_before_dispatch<S>(
        &mut self,
        special: [u32; 3],
        sink: &mut S,
    ) -> Result<(), Dx12Error>
    where
        P: Dx12PipelineRef<Group = G>,
        G: Dx12GroupRef,
        S: RootCommandSink<P, G>,
    {
        self.ensure_validated()?;
        let pipeline = self.pipeline.as_ref().expect("validated above");

        let new_sig = pipeline.signature_ptr();
        if self.signature_ptr != new_sig {
            sink.set_root_signature(pipeline);
            self.signature_ptr = new_sig;
            let mut active_mask = 0u32;
            for slot in 0..MAX_BIND_GROUPS {
                if pipeline.bind_group_info(slot).is_some() {
                    active_mask |= 1u32 << slot;
                }
            }
            self.dirty_groups = active_mask;
            self.immediates_dirty = pipeline.immediates_root().is_some();
            if let Some(root_idx) = pipeline.sampler_heap_root() {
                sink.set_sampler_heap(root_idx);
            }
            self.special_constants = None;
            self.special_dirty = true;
        }

        let new_pso = pipeline.pso_ptr();
        if self.applied_pso_ptr != new_pso {
            sink.set_pipeline_state(pipeline);
            self.applied_pso_ptr = new_pso;
        }

        let mut active_dirty = 0u32;
        for slot in 0..MAX_BIND_GROUPS {
            let bit = 1u32 << slot;
            if (self.dirty_groups & bit) != 0 && pipeline.bind_group_info(slot).is_some() {
                if let GroupSlot::Bound(bound) = &self.groups[slot] {
                    sink.prepare_bind_group(&bound.group)?;
                    active_dirty |= bit;
                }
            }
        }
        sink.flush_barriers();

        for slot in 0..MAX_BIND_GROUPS {
            let bit = 1u32 << slot;
            if (active_dirty & bit) == 0 {
                continue;
            }
            let info = pipeline.bind_group_info(slot).expect("validated above");
            let GroupSlot::Bound(bound) = &self.groups[slot] else { unreachable!("validated above") };
            emit_bind_group(&bound.group, bound.dynamic_offsets.as_slice(), info, sink);
            self.dirty_groups &= !bit;
        }

        if self.immediates_dirty {
            if let Some((root_idx, layout_dwords)) = pipeline.immediates_root() {
                let cap = (layout_dwords as usize).min(MAX_IMMEDIATE_DWORDS);
                let count = self.immediates.len().min(cap);
                if self.immediates_cleared {
                    if cap > 0 {
                        let mut padded = [0u32; MAX_IMMEDIATE_DWORDS];
                        padded[..count].copy_from_slice(&self.immediates[..count]);
                        sink.set_root_constants(root_idx, 0, &padded[..cap]);
                    }
                    self.immediates_cleared = false;
                    self.immediates_flushed = count > 0;
                } else if count > 0 {
                    sink.set_root_constants(root_idx, 0, &self.immediates[..count]);
                    self.immediates_flushed = true;
                }
            }
            self.immediates_dirty = false;
        }

        if self.special_dirty || self.special_constants != Some(special) {
            sink.set_root_constants(pipeline.special_constants_root(), 0, &special);
            self.special_constants = Some(special);
            self.special_dirty = false;
        }

        Ok(())
    }
}

/// Deferred render-pass bind, root-signature, immediate, and vertex-buffer stride state.
pub(crate) struct GraphicsPassState<P: Dx12GraphicsPipelineRef, G> {
    root: PassBindState<P, G>,
    applied_topology: Option<P::Topology>,
    vertex_buffers: [Option<PendingVertexBuffer>; MAX_VERTEX_BUFFERS],
    dirty_vbos: u32,
    bound_vertex_slots: u32,
    has_index_buffer: bool,
}

/// Concrete direct-DX12 graphics pass state stored on [`super::Dx12CommandEncoder`].
pub(crate) type Dx12GraphicsPassState = GraphicsPassState<Dx12RenderPipeline, Dx12BindGroup>;

impl<P: Dx12GraphicsPipelineRef, G> Default for GraphicsPassState<P, G> {
    fn default() -> Self { Self::new() }
}

impl<P: Dx12GraphicsPipelineRef, G> GraphicsPassState<P, G> {
    pub(crate) fn new() -> Self {
        Self {
            root: PassBindState::new(),
            applied_topology: None,
            vertex_buffers: [None; MAX_VERTEX_BUFFERS],
            dirty_vbos: 0,
            bound_vertex_slots: 0,
            has_index_buffer: false,
        }
    }

    pub(crate) fn reset(&mut self) {
        self.root.reset();
        self.applied_topology = None;
        self.vertex_buffers = [None; MAX_VERTEX_BUFFERS];
        self.dirty_vbos = 0;
        self.bound_vertex_slots = 0;
        self.has_index_buffer = false;
    }

    #[inline]
    pub(crate) fn set_index_buffer(&mut self) { self.has_index_buffer = true; }

    #[inline]
    pub(crate) fn clear_index_buffer(&mut self) { self.has_index_buffer = false; }

    #[inline]
    pub(crate) fn validate_index_buffer(&self) -> Result<(), Dx12Error> {
        if self.has_index_buffer {
            Ok(())
        } else {
            Err(Dx12Error::InvalidArgument("index buffer must be bound before indexed draw".into()))
        }
    }

    pub(crate) fn set_pipeline(&mut self, pipeline: &P) { self.root.set_pipeline(pipeline); }
    pub(crate) fn clear_pipeline(&mut self) {
        self.root.clear_pipeline();
        self.vertex_buffers = [None; MAX_VERTEX_BUFFERS];
        self.dirty_vbos = 0;
        self.bound_vertex_slots = 0;
    }
    pub(crate) fn try_set_immediates(&mut self, offset: u32, data: &[u8]) -> Result<(), Dx12Error> {
        self.root.try_set_immediates(offset, data)
    }

    #[cfg(test)]
    pub(crate) fn set_immediates(&mut self, offset: u32, data: &[u8]) {
        if self.root.try_set_immediates(offset, data).is_err() {}
    }

    pub(crate) fn clear_bind_group(&mut self, index: u32, dynamic_offsets: &[u32]) -> Result<(), Dx12Error> {
        self.root.clear_bind_group(index, dynamic_offsets)
    }

    pub(crate) fn poison_bind_group(&mut self, index: u32) -> Result<(), Dx12Error> {
        self.root.poison_bind_group(index)
    }

    pub(crate) fn clear_vertex_buffer(&mut self, slot: u32) {
        if let Ok(idx) = usize::try_from(slot)
            && idx < MAX_VERTEX_BUFFERS
        {
            let bit = 1u32 << idx;
            self.vertex_buffers[idx] = None;
            self.dirty_vbos &= !bit;
            self.bound_vertex_slots &= !bit;
        }
    }

    pub(crate) fn set_vertex_buffer(&mut self, slot: u32, gpu_va: u64, size: u32) -> Result<(), Dx12Error> {
        let idx = usize::try_from(slot)
            .ok()
            .filter(|&i| i < MAX_VERTEX_BUFFERS)
            .ok_or_else(|| Dx12Error::InvalidArgument(format!("vertex buffer slot {slot} out of range")))?;
        let bit = 1u32 << idx;
        if (self.bound_vertex_slots & bit) != 0
            && self.vertex_buffers[idx].is_some_and(|e| e.gpu_va == gpu_va && e.size == size)
        {
            return Ok(());
        }
        self.vertex_buffers[idx] = Some(PendingVertexBuffer { gpu_va, size, applied_stride: None });
        self.dirty_vbos |= bit;
        self.bound_vertex_slots |= bit;
        Ok(())
    }
}

impl<P: Dx12GraphicsPipelineRef<Group = G>, G: Dx12GroupRef> GraphicsPassState<P, G> {
    pub(crate) fn set_bind_group(&mut self, index: u32, group: &G, dynamic_offsets: &[u32]) -> Result<(), Dx12Error> {
        self.root.set_bind_group(index, group, dynamic_offsets)
    }

    #[cfg(test)]
    pub(crate) fn validated_groups(&self) -> u32 { self.root.validated_groups() }

    pub(crate) fn flush_before_draw<S>(
        &mut self,
        special: [u32; 3],
        sink: &mut S,
    ) -> Result<(), Dx12Error>
    where
        S: GraphicsCommandSink<P, G>,
    {
        self.root.ensure_validated()?;
        let pipeline = self.root.pipeline.as_ref().expect("validated above");
        let required = pipeline.required_vertex_slots();
        let missing = required & !self.bound_vertex_slots;
        if missing != 0 {
            return Err(Dx12Error::InvalidArgument(format!(
                "vertex buffer slot {} must be bound before draw",
                missing.trailing_zeros()
            )));
        }
        self.root.flush_before_dispatch(special, sink)?;
        let pipeline = self.root.pipeline.as_ref().expect("validated by root flush");
        let topology = pipeline.topology();
        if self.applied_topology != Some(topology) {
            sink.set_primitive_topology(topology);
            self.applied_topology = Some(topology);
        }
        for (slot, &stride) in pipeline.vertex_strides().iter().enumerate().take(MAX_VERTEX_BUFFERS) {
            let bit = 1u32 << slot;
            if (required & bit) == 0 {
                continue;
            }
            let is_dirty = (self.dirty_vbos & bit) != 0;
            let Some(vbo) = self.vertex_buffers[slot].as_mut() else {
                return Err(Dx12Error::InvalidArgument(format!(
                    "vertex buffer slot {slot} must be bound before draw"
                )));
            };
            if is_dirty || vbo.applied_stride != Some(stride) {
                sink.set_vertex_buffer(slot as u32, vbo.gpu_va, vbo.size, stride);
                vbo.applied_stride = Some(stride);
            }
            self.dirty_vbos &= !bit;
        }
        Ok(())
    }
}
