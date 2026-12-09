//! Metal 3 Tier 2 argument-buffer construction, indirect resource residency (`useResource`),
//! `_mslBufferSizes` upload, and binding-array shader capability/layout validation (`#4571`).
//!
//! Each `BindGroupLayoutEntry` with `count: Some(N)` maps to a single shared, read-only,
//! hazard-untracked `MTLBuffer` holding `actual_len` 8-byte slots (`MTLResourceID` for textures
//! and samplers; 64-bit `gpuAddress + offset` for uniform and storage buffers), matching
//! `wgpu-hal` 30.0.1 and Naga's `NagaArgumentBufferWrapper<T>* [[buffer(slot)]]` lowering.

use std::ptr::NonNull;
use std::sync::Arc;

#[cfg(debug_assertions)]
use objc2_foundation::NSString;
use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2_metal::{
    MTLBuffer, MTLComputeCommandEncoder, MTLDevice, MTLRenderCommandEncoder, MTLRenderStages,
    MTLResource, MTLResourceID, MTLResourceOptions, MTLResourceUsage, MTLSamplerState, MTLTexture,
};
use parking_lot::Mutex;
use wgpu::naga::{
    self,
    valid::{Capabilities, ValidationFlags, Validator},
};

use crate::binding_array::{
    ARGUMENT_ENTRY_BYTES, TextureArrayElemInfo, argument_buffer_byte_len,
    validate_array_binding_len, validate_buffer_array_element, validate_single_binding_expected,
    validate_texture_array_element,
};
use super::binding::{BoundGroup, SmallU32};
use super::encode::Rec;
use super::layout::{Counts, GroupRaw, LayoutRaw, STAGES, track_view};
use super::pass::note_vertex_slot_clobber;
use super::resource::{BufferRaw, MetalBuffer, MetalSampler, MetalView, ViewRaw};
use super::submit::Keep;
use super::{MAX_IMMEDIATE_SIZE, Obj, Shared, send_sync};

/// Strongly retained indirect resource referenced by a Tier 2 argument buffer.
///
/// Metal's `useResource:` declares residency and hazard tracking without retaining the object, so
/// `GroupRaw` holds every indirect texture and pinned buffer until the bind group and all
/// submitted command buffers referencing it have completed.
#[derive(Debug)]
pub(super) enum IndirectResource {
    Texture(Obj<dyn MTLTexture>),
    Buffer(Arc<BufferRaw>),
}

impl IndirectResource {
    fn as_mtl_resource(&self) -> &ProtocolObject<dyn MTLResource> {
        match self {
            Self::Texture(tex) => ProtocolObject::<dyn MTLResource>::from_ref(&**tex),
            Self::Buffer(buf) => ProtocolObject::<dyn MTLResource>::from_ref(&*buf.raw),
        }
    }
}

/// Deduplicated indirect residency declaration for a single `MTLTexture` or `MTLBuffer` inside a
/// `BindGroup`'s argument buffers.
#[derive(Debug)]
pub(super) struct ResourceUse {
    resource: IndirectResource,
    usage: MTLResourceUsage,
    render_stages: MTLRenderStages,
    compute: bool,
}

send_sync!(ResourceUse);

struct EntryCtx<'a> {
    shared: &'a Shared,
    entry: &'a wgpu::BindGroupLayoutEntry,
    label: &'a str,
    stages: MTLRenderStages,
    compute: bool,
    usage: MTLResourceUsage,
}

impl EntryCtx<'_> {
    fn visible(&self) -> bool {
        !self.stages.is_empty() || self.compute
    }

    fn fail<T>(&self, group: &mut GroupRaw, msg: String) -> Option<T> {
        self.shared.report(wgpu::ErrorFilter::Validation, msg);
        group.invalid = true;
        None
    }

    fn check_len(&self, group: &mut GroupRaw, actual: usize) -> Option<()> {
        match validate_array_binding_len(
            self.shared.device_features,
            self.entry.count,
            actual,
            self.entry.binding,
            self.label,
        ) {
            Ok(()) => Some(()),
            Err(msg) => self.fail(group, msg),
        }
    }
}

fn render_stages(visibility: wgpu::ShaderStages) -> MTLRenderStages {
    let mut stages = MTLRenderStages::empty();
    if visibility.contains(wgpu::ShaderStages::VERTEX) {
        stages |= MTLRenderStages::Vertex;
    }
    if visibility.contains(wgpu::ShaderStages::FRAGMENT) {
        stages |= MTLRenderStages::Fragment;
    }
    stages
}

fn resource_usage(ty: &wgpu::BindingType) -> MTLResourceUsage {
    match *ty {
        // `MTLResourceUsageSample` is deprecated in macOS 13 / iOS 16 with replacement
        // `MTLResourceUsageRead`, which covers both `sample()` and `read()` (`textureLoad`).
        wgpu::BindingType::Texture { .. } => MTLResourceUsage::Read,
        wgpu::BindingType::StorageTexture { access, .. } => match access {
            wgpu::StorageTextureAccess::ReadOnly => MTLResourceUsage::Read,
            wgpu::StorageTextureAccess::WriteOnly => MTLResourceUsage::Write,
            wgpu::StorageTextureAccess::ReadWrite | wgpu::StorageTextureAccess::Atomic => {
                MTLResourceUsage::Read | MTLResourceUsage::Write
            }
        },
        wgpu::BindingType::Buffer { ty, .. } => match ty {
            wgpu::BufferBindingType::Uniform
            | wgpu::BufferBindingType::Storage { read_only: true } => MTLResourceUsage::Read,
            wgpu::BufferBindingType::Storage { read_only: false } => {
                MTLResourceUsage::Read | MTLResourceUsage::Write
            }
        },
        _ => MTLResourceUsage::empty(),
    }
}

fn push_indirect_resource(
    list: &mut Vec<ResourceUse>,
    resource: IndirectResource,
    usage: MTLResourceUsage,
    stages: MTLRenderStages,
    compute: bool,
) {
    let target = std::ptr::from_ref(resource.as_mtl_resource());
    if let Some(existing) = list
        .iter_mut()
        .find(|e| std::ptr::addr_eq(std::ptr::from_ref(e.resource.as_mtl_resource()), target))
    {
        existing.usage |= usage;
        existing.render_stages |= stages;
        existing.compute |= compute;
        return;
    }
    list.push(ResourceUse { resource, usage, render_stages: stages, compute });
}

fn push_retained_sampler(list: &mut Vec<Obj<dyn MTLSamplerState>>, sampler: Obj<dyn MTLSamplerState>) {
    let target = Retained::as_ptr(&sampler);
    if !list.iter().any(|e| std::ptr::addr_eq(Retained::as_ptr(e), target)) {
        list.push(sampler);
    }
}

fn view_matches_device(shared: &Shared, view: &ViewRaw) -> bool {
    if let Some(id) = view.device_id {
        return id == shared.device_id();
    }
    match &view.raw {
        Some(mtl) => Retained::as_ptr(&mtl.device()) == Retained::as_ptr(&shared.device),
        None => true,
    }
}

fn allocate_arg_buffer(shared: &Shared, element_count: usize, label: &str) -> Option<Obj<dyn MTLBuffer>> {
    let Some(byte_len) = argument_buffer_byte_len(element_count) else {
        shared.report(
            wgpu::ErrorFilter::Validation,
            format!("{label}: binding array length {element_count} overflows argument buffer size"),
        );
        return None;
    };
    #[cfg(test)]
    if shared.take_fault(super::device::fault::ARGUMENT_BUFFER) {
        shared.report(
            wgpu::ErrorFilter::OutOfMemory,
            format!("{label}: Metal could not allocate {byte_len}-byte binding array argument buffer"),
        );
        return None;
    }
    let options = MTLResourceOptions::StorageModeShared | MTLResourceOptions::HazardTrackingModeUntracked;
    let Some(buf) = shared.device.newBufferWithLength_options(byte_len, options) else {
        shared.report(
            wgpu::ErrorFilter::OutOfMemory,
            format!("{label}: Metal could not allocate {byte_len}-byte binding array argument buffer"),
        );
        return None;
    };
    #[cfg(debug_assertions)]
    buf.setLabel(Some(&NSString::from_str("rune metal binding array")));
    Some(buf)
}

#[allow(unsafe_code)]
fn write_entries<T: Copy>(buf: &ProtocolObject<dyn MTLBuffer>, items: &[T]) {
    const { assert!(std::mem::size_of::<T>() == ARGUMENT_ENTRY_BYTES) };
    let base = buf.contents().cast::<T>().as_ptr();
    for (idx, &item) in items.iter().enumerate() {
        // SAFETY: `buf` was allocated with `items.len() * ARGUMENT_ENTRY_BYTES` bytes and is not
        // yet visible to any GPU command buffer; `write_unaligned` avoids alignment assumptions.
        unsafe { base.add(idx).write_unaligned(item) };
    }
}

fn build_texture_array(
    ctx: &EntryCtx<'_>,
    group: &mut GroupRaw,
    views: &[&wgpu::TextureView],
) -> Option<Option<Obj<dyn MTLBuffer>>> {
    let (binding, label) = (ctx.entry.binding, ctx.label);
    ctx.check_len(group, views.len())?;
    if !matches!(ctx.entry.ty, wgpu::BindingType::Texture { .. } | wgpu::BindingType::StorageTexture { .. }) {
        return ctx.fail(group, format!("{label}: binding {binding} layout type {:?} does not accept TextureViewArray", ctx.entry.ty));
    }
    let mut ids: Vec<MTLResourceID> = Vec::with_capacity(views.len());
    for (idx, view) in views.iter().enumerate() {
        let Some(mv) = view.as_custom::<MetalView>() else {
            return ctx.fail(group, format!("{label}: binding {binding}[{idx}] TextureView does not belong to Rune's Metal backend"));
        };
        if !view_matches_device(ctx.shared, &mv.raw) {
            return ctx.fail(group, format!("{label}: binding {binding}[{idx}] TextureView belongs to a different Metal device"));
        }
        let Some(raw) = &mv.raw.raw else {
            group.invalid = true;
            return None;
        };
        let info = TextureArrayElemInfo {
            format: mv.raw.format,
            aspect: mv.raw.aspect,
            dimension: mv.raw.dimension,
            sample_count: mv.raw.sample_count,
            usage: mv.raw.usage,
        };
        if let Err(msg) = validate_texture_array_element(&ctx.entry.ty, info, binding, idx, label) {
            return ctx.fail(group, msg);
        }
        track_view(group, &mv.raw);
        ids.push(raw.gpuResourceID());
        if ctx.visible() {
            push_indirect_resource(&mut group.indirect_resources, IndirectResource::Texture(raw.clone()), ctx.usage, ctx.stages, ctx.compute);
        }
    }
    if !ctx.visible() { return Some(None) }
    let Some(buf) = allocate_arg_buffer(ctx.shared, ids.len(), label) else {
        group.invalid = true;
        return None;
    };
    write_entries(&buf, &ids);
    Some(Some(buf))
}

fn build_sampler_array(
    ctx: &EntryCtx<'_>,
    group: &mut GroupRaw,
    samplers: &[&wgpu::Sampler],
) -> Option<Option<Obj<dyn MTLBuffer>>> {
    let (binding, label) = (ctx.entry.binding, ctx.label);
    let device_id = ctx.shared.device_id();
    ctx.check_len(group, samplers.len())?;
    if !matches!(ctx.entry.ty, wgpu::BindingType::Sampler(_)) {
        return ctx.fail(group, format!("{label}: binding {binding} layout type {:?} does not accept SamplerArray", ctx.entry.ty));
    }
    let mut ids: Vec<MTLResourceID> = Vec::with_capacity(samplers.len());
    for (idx, sampler) in samplers.iter().enumerate() {
        let Some(ms) = sampler.as_custom::<MetalSampler>() else {
            return ctx.fail(group, format!("{label}: binding {binding}[{idx}] sampler does not belong to Rune's Metal backend"));
        };
        if ms.raw.device_id != device_id {
            return ctx.fail(group, format!("{label}: binding {binding}[{idx}] sampler belongs to a different Metal device"));
        }
        let Some(raw) = &ms.raw.raw else {
            group.invalid = true;
            return None;
        };
        if !ms.raw.supports_argument_buffers {
            return ctx.fail(group, format!("{label}: binding {binding}[{idx}] sampler was not created with argument buffer support (enable TEXTURE_BINDING_ARRAY)"));
        }
        ids.push(raw.gpuResourceID());
        if ctx.visible() {
            push_retained_sampler(&mut group.retained_samplers, raw.clone());
        }
    }
    if !ctx.visible() { return Some(None) }
    let Some(buf) = allocate_arg_buffer(ctx.shared, ids.len(), label) else {
        group.invalid = true;
        return None;
    };
    write_entries(&buf, &ids);
    Some(Some(buf))
}

fn build_buffer_array(
    ctx: &EntryCtx<'_>,
    group: &mut GroupRaw,
    bindings: &[wgpu::BufferBinding<'_>],
) -> Option<Option<Obj<dyn MTLBuffer>>> {
    let (binding, label) = (ctx.entry.binding, ctx.label);
    let device_id = ctx.shared.device_id();
    ctx.check_len(group, bindings.len())?;
    if !matches!(ctx.entry.ty, wgpu::BindingType::Buffer { .. }) {
        return ctx.fail(group, format!("{label}: binding {binding} layout type {:?} does not accept BufferArray", ctx.entry.ty));
    }
    let is_storage = matches!(ctx.entry.ty, wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Storage { .. }, .. });
    let mut addrs: Vec<u64> = Vec::with_capacity(bindings.len());
    for (idx, bb) in bindings.iter().enumerate() {
        let Some(mb) = bb.buffer.as_custom::<MetalBuffer>() else {
            return ctx.fail(group, format!("{label}: binding {binding}[{idx}] buffer does not belong to Rune's Metal backend"));
        };
        if mb.shared.device_id() != device_id {
            return ctx.fail(group, format!("{label}: binding {binding}[{idx}] buffer belongs to a different Metal device"));
        }
        if !mb.store.is_valid() {
            group.invalid = true;
            return None;
        }
        let effective = match validate_buffer_array_element(&ctx.entry.ty, mb.usage, mb.store.size(), bb.offset, bb.size, binding, idx, label) {
            Ok(size) => size,
            Err(msg) => return ctx.fail(group, msg),
        };
        // Pin the buffer's `Store` so later CPU writes stage via blit into this exact
        // `MTLBuffer` instead of swapping in a spare with a different `gpuAddress()`.
        let Some(raw) = mb.store.gpu_write() else {
            group.invalid = true;
            return None;
        };
        let Some(addr) = raw.raw.gpuAddress().checked_add(bb.offset) else {
            return ctx.fail(group, format!("{label}: binding {binding}[{idx}] buffer GPU address + offset overflows u64"));
        };
        addrs.push(addr);
        if is_storage {
            group.sizes.push((binding, u32::try_from(idx).unwrap_or(u32::MAX), u32::try_from(effective).unwrap_or(u32::MAX)));
        }
        if ctx.visible() {
            push_indirect_resource(&mut group.indirect_resources, IndirectResource::Buffer(raw), ctx.usage, ctx.stages, ctx.compute);
        }
    }
    if !ctx.visible() { return Some(None) }
    let Some(buf) = allocate_arg_buffer(ctx.shared, addrs.len(), label) else {
        group.invalid = true;
        return None;
    };
    write_entries(&buf, &addrs);
    Some(Some(buf))
}

/// Validates and populates a single `count: Some(_)` bind group entry into `group`, advancing
/// `counts` for each visible stage. Returns `false` when validation or allocation fails (setting
/// `group.invalid = true` and reporting into the device error scope unless propagating a prior OOM).
pub(super) fn bind_array_entry(
    shared: &Shared,
    group: &mut GroupRaw,
    counts: &mut [Counts; 3],
    entry: &wgpu::BindGroupLayoutEntry,
    resource: &wgpu::BindingResource<'_>,
    label: &str,
) -> bool {
    let ctx = EntryCtx {
        shared,
        entry,
        label,
        stages: render_stages(entry.visibility),
        compute: entry.visibility.contains(wgpu::ShaderStages::COMPUTE),
        usage: resource_usage(&entry.ty),
    };
    let built = match resource {
        wgpu::BindingResource::TextureViewArray(views) => build_texture_array(&ctx, group, views),
        wgpu::BindingResource::SamplerArray(samplers) => build_sampler_array(&ctx, group, samplers),
        wgpu::BindingResource::BufferArray(bindings) => build_buffer_array(&ctx, group, bindings),
        wgpu::BindingResource::AccelerationStructureArray(_) => {
            ctx.fail(group, super::unsupported_message(format_args!("acceleration structure binding arrays")))
        }
        _ => {
            if let Err(msg) = validate_single_binding_expected(entry.count, entry.binding, label) {
                shared.report(wgpu::ErrorFilter::Validation, msg);
            }
            group.invalid = true;
            None
        }
    };
    let Some(arg_buf) = built else { return false };
    if let Some(arg_buf) = arg_buf {
        for (s, stage) in STAGES.iter().enumerate() {
            if !entry.visibility.contains(*stage) { continue }
            let Some(next) = counts[s].buffers.checked_add(1) else {
                shared.report(wgpu::ErrorFilter::Validation, format!("{label}: stage buffer binding slots exceed maximum (255)"));
                group.invalid = true;
                return false;
            };
            group.stages[s].arg_buffers.push((counts[s].buffers, arg_buf.clone()));
            counts[s].buffers = next;
        }
    }
    true
}

/// Binds stage argument buffers for a render encoder (`stage == 0` vertex, `stage == 1` fragment).
#[allow(unsafe_code)]
pub(super) fn apply_render(
    enc: &Obj<dyn MTLRenderCommandEncoder>,
    stage: usize,
    base_buffers: u8,
    arg_buffers: &[(u8, Obj<dyn MTLBuffer>)],
    vertex_clobbered: &mut u8,
) {
    for (slot, buf) in arg_buffers {
        let at = usize::from(base_buffers + slot);
        // SAFETY: `at` matches the pipeline layout slot Naga compiled against, and `buf` stays
        // alive inside `GroupRaw` in the pass's keep list until the command buffer finishes.
        unsafe {
            if stage == 0 {
                enc.setVertexBuffer_offset_atIndex(Some(buf), 0, at);
                note_vertex_slot_clobber(at, vertex_clobbered);
            } else {
                enc.setFragmentBuffer_offset_atIndex(Some(buf), 0, at);
            }
        }
    }
}

/// Declares indirect textures and buffers resident for a render command encoder.
pub(super) fn use_render_resources(enc: &Obj<dyn MTLRenderCommandEncoder>, resources: &[ResourceUse]) {
    for entry in resources {
        if !entry.render_stages.is_empty() {
            enc.useResource_usage_stages(entry.resource.as_mtl_resource(), entry.usage, entry.render_stages);
        }
    }
}

/// Binds argument buffers and declares indirect resources resident for a compute command encoder.
#[allow(unsafe_code)]
pub(super) fn apply_compute(
    enc: &Obj<dyn MTLComputeCommandEncoder>,
    base_buffers: u8,
    arg_buffers: &[(u8, Obj<dyn MTLBuffer>)],
    resources: &[ResourceUse],
) {
    for (slot, buf) in arg_buffers {
        let at = usize::from(base_buffers + slot);
        // SAFETY: `at` matches the pipeline layout slot Naga compiled against, and `buf` stays
        // alive inside `GroupRaw` in the pass's keep list until the command buffer finishes.
        unsafe { enc.setBuffer_offset_atIndex(Some(buf), 0, at) };
    }
    for entry in resources {
        if entry.compute {
            enc.useResource_usage(entry.resource.as_mtl_resource(), entry.usage);
        }
    }
}

fn fill_sizes_scratch(groups: &[BoundGroup], sized: &[(naga::ResourceBinding, u32)], scratch: &mut SmallU32) {
    scratch.clear();
    for &(binding, array_index) in sized {
        let size = groups
            .get(binding.group as usize)
            .and_then(|slot| slot.group.as_ref())
            .and_then(|g| g.sizes.iter().find(|&&(at, idx, _)| at == binding.binding && idx == array_index))
            .map_or(0, |&(_, _, size)| size);
        scratch.push(size);
    }
}

/// Uploads `_mslBufferSizes` for render stage `stage` (inline bytes up to 4 KB, falling back to a
/// transient shared `MTLBuffer` when a large storage binding array exceeds Metal's inline limit).
#[allow(unsafe_code, clippy::too_many_arguments)]
pub(super) fn upload_render_sizes(
    rec: &Mutex<Rec>,
    enc: &Obj<dyn MTLRenderCommandEncoder>,
    stage: usize,
    slot: u8,
    groups: &[BoundGroup],
    sized: &[(naga::ResourceBinding, u32)],
    scratch: &mut SmallU32,
    keep: &mut Keep,
    vertex_clobbered: &mut u8,
) -> bool {
    fill_sizes_scratch(groups, sized, scratch);
    let data = scratch.as_slice();
    let byte_len = std::mem::size_of_val(data);
    let at = usize::from(slot);
    if byte_len <= MAX_IMMEDIATE_SIZE as usize {
        let ptr = NonNull::from(data).cast();
        // SAFETY: Metal copies `byte_len` bytes before returning; `byte_len <= 4096`.
        unsafe {
            if stage == 0 {
                enc.setVertexBytes_length_atIndex(ptr, byte_len, at);
                note_vertex_slot_clobber(at, vertex_clobbered);
            } else {
                enc.setFragmentBytes_length_atIndex(ptr, byte_len, at);
            }
        }
        return true;
    }
    let shared = rec.lock().shared_arc();
    let Some(raw) = BufferRaw::with_bytes(&shared, bytemuck::cast_slice(data), Some("rune metal sizes")) else {
        shared.report(wgpu::ErrorFilter::OutOfMemory, format!("Metal could not allocate {byte_len}-byte storage sizes buffer"));
        return false;
    };
    let raw = Arc::new(raw);
    // SAFETY: `at` matches the compiled sizes buffer slot and `raw` stays alive in `keep`.
    unsafe {
        if stage == 0 {
            enc.setVertexBuffer_offset_atIndex(Some(&raw.raw), 0, at);
            note_vertex_slot_clobber(at, vertex_clobbered);
        } else {
            enc.setFragmentBuffer_offset_atIndex(Some(&raw.raw), 0, at);
        }
    }
    keep.push(raw as Arc<dyn std::any::Any + Send + Sync>);
    true
}

/// Uploads `_mslBufferSizes` for a compute pass (inline bytes up to 4 KB, else transient buffer).
#[allow(unsafe_code)]
pub(super) fn upload_compute_sizes(
    rec: &Mutex<Rec>,
    enc: &Obj<dyn MTLComputeCommandEncoder>,
    slot: u8,
    groups: &[BoundGroup],
    sized: &[(naga::ResourceBinding, u32)],
    scratch: &mut SmallU32,
    keep: &mut Keep,
) -> bool {
    fill_sizes_scratch(groups, sized, scratch);
    let data = scratch.as_slice();
    let byte_len = std::mem::size_of_val(data);
    let at = usize::from(slot);
    if byte_len <= MAX_IMMEDIATE_SIZE as usize {
        // SAFETY: Metal copies `byte_len` bytes before returning; `byte_len <= 4096`.
        unsafe { enc.setBytes_length_atIndex(NonNull::from(data).cast(), byte_len, at) };
        return true;
    }
    let shared = rec.lock().shared_arc();
    let Some(raw) = BufferRaw::with_bytes(&shared, bytemuck::cast_slice(data), Some("rune metal sizes")) else {
        shared.report(wgpu::ErrorFilter::OutOfMemory, format!("Metal could not allocate {byte_len}-byte storage sizes buffer"));
        return false;
    };
    let raw = Arc::new(raw);
    // SAFETY: `at` matches the compiled sizes buffer slot and `raw` stays alive in `keep`.
    unsafe { enc.setBuffer_offset_atIndex(Some(&raw.raw), 0, at) };
    keep.push(raw as Arc<dyn std::any::Any + Send + Sync>);
    true
}

/// Returns Naga validation capabilities with the 9 binding-array bits gated strictly on
/// `features` (`wgpu-naga-bridge` 30.0.1 parity) while leaving non-array capability bits enabled.
fn binding_array_naga_caps(features: wgpu::Features) -> Capabilities {
    let mut caps = Capabilities::all();
    let has_tex = features.contains(wgpu::Features::TEXTURE_BINDING_ARRAY);
    let has_buf = features.contains(wgpu::Features::BUFFER_BINDING_ARRAY);
    let has_storage = features.contains(wgpu::Features::STORAGE_RESOURCE_BINDING_ARRAY);
    let non_uniform = features.contains(wgpu::Features::SAMPLED_TEXTURE_AND_STORAGE_BUFFER_ARRAY_NON_UNIFORM_INDEXING);
    caps.set(Capabilities::TEXTURE_AND_SAMPLER_BINDING_ARRAY, has_tex);
    caps.set(Capabilities::BUFFER_BINDING_ARRAY, has_buf);
    caps.set(Capabilities::STORAGE_TEXTURE_BINDING_ARRAY, has_tex && has_storage);
    caps.set(Capabilities::STORAGE_BUFFER_BINDING_ARRAY, has_buf && has_storage);
    caps.set(Capabilities::TEXTURE_AND_SAMPLER_BINDING_ARRAY_NON_UNIFORM_INDEXING, non_uniform);
    caps.set(Capabilities::STORAGE_BUFFER_BINDING_ARRAY_NON_UNIFORM_INDEXING, non_uniform);
    caps.set(Capabilities::BUFFER_BINDING_ARRAY_NON_UNIFORM_INDEXING, features.contains(wgpu::Features::UNIFORM_BUFFER_BINDING_ARRAYS));
    caps.set(Capabilities::STORAGE_TEXTURE_BINDING_ARRAY_NON_UNIFORM_INDEXING, features.contains(wgpu::Features::STORAGE_TEXTURE_ARRAY_NON_UNIFORM_INDEXING));
    caps.set(Capabilities::ACCELERATION_STRUCTURE_BINDING_ARRAY, features.contains(wgpu::Features::ACCELERATION_STRUCTURE_BINDING_ARRAY));
    caps
}

/// Validates binding-array Naga capabilities (including non-uniform indexing) against
/// `device_features` and verifies that every global used by `ep_index` matches `layout`'s
/// `count.is_some()`.
pub(super) fn validate_stage_binding_arrays(
    module: &naga::Module,
    info: &naga::valid::ModuleInfo,
    source: &str,
    ep_name: &str,
    ep_index: usize,
    layout: &LayoutRaw,
    device_features: wgpu::Features,
) -> Result<(), String> {
    let ep_info = info.get_entry_point(ep_index);
    let mut uses_binding_array = false;
    for (handle, var) in module.global_variables.iter() {
        if ep_info[handle].is_empty() { continue }
        let Some(br) = var.binding else { continue };
        let shader_is_array = matches!(module.types[var.ty].inner, naga::TypeInner::BindingArray { .. });
        uses_binding_array |= shader_is_array;
        if let Some(entry) = layout.entry(br.group, br.binding)
            && shader_is_array != entry.count.is_some()
        {
            return Err(format!(
                "{ep_name}: @group({}) @binding({}) shader binding_array ({shader_is_array}) does not match pipeline layout count ({:?})",
                br.group, br.binding, entry.count,
            ));
        }
    }
    if uses_binding_array {
        Validator::new(ValidationFlags::all(), binding_array_naga_caps(device_features))
            .validate(module)
            .map_err(|e| format!("{ep_name}: {}", e.emit_to_string(source)))?;
    }
    Ok(())
}