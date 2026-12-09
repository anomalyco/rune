//! Native Metal acceleration structures (BLAS & TLAS) and ray queries (`EXPERIMENTAL_RAY_QUERY`):
//! triangle and AABB geometry builds, hardware refits, asynchronous BLAS compaction, render &
//! compute binding, and dual residency (`MTLResidencySet` on macOS 15+ / iOS 18+, `useResource`
//! fallback on macOS 13–14).

#![allow(unsafe_code)]

mod build;

use std::any::Any;
use std::sync::Arc;

use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::ProtocolObject;
use objc2_foundation::NSArray;
#[cfg(debug_assertions)]
use objc2_foundation::NSString;
#[cfg(debug_assertions)]
use objc2_metal::MTLResource;
use objc2_metal::{
    MTLAccelerationStructure, MTLAccelerationStructureBoundingBoxGeometryDescriptor,
    MTLAccelerationStructureCommandEncoder,
    MTLAccelerationStructureDescriptor, MTLAccelerationStructureGeometryDescriptor,
    MTLAccelerationStructureInstanceDescriptorType,
    MTLAccelerationStructureTriangleGeometryDescriptor, MTLAccelerationStructureUsage,
    MTLAttributeFormat, MTLBuffer, MTLCommandBuffer, MTLComputeCommandEncoder, MTLDevice,
    MTLIndexType, MTLIndirectAccelerationStructureInstanceDescriptor,
    MTLInstanceAccelerationStructureDescriptor, MTLPrimitiveAccelerationStructureDescriptor,
    MTLRenderCommandEncoder, MTLRenderStages, MTLResidencySet, MTLResidencySetDescriptor,
    MTLResourceUsage,
};
use parking_lot::Mutex;
use wgpu::custom::*;

use crate::ray_query::{
    BlasGeometryShape, STANDARD_MAX_PRIMITIVES, validate_create_blas, validate_create_tlas,
};
use super::encode::Rec;
use super::layout::{COMPUTE, Counts, GroupRaw};
use super::pass::note_vertex_slot_clobber;
use super::resource::BufferRaw;
use super::submit::Keep;
use super::{Obj, Shared, send_sync};

pub(super) use build::{encode_build, mark_built, validate_stage_ray_query};

const _: () = assert!(
    std::mem::size_of::<MTLIndirectAccelerationStructureInstanceDescriptor>()
        == crate::ray_query::INDIRECT_INSTANCE_DESCRIPTOR_BYTES,
);

/// Compaction lifecycle for a bottom-level acceleration structure.
#[derive(Debug, Default)]
pub(super) enum CompactState {
    #[default]
    Idle,
    Waiting,
    Ready { size: u64 },
    Compacted,
}

#[derive(Debug, Default)]
pub(super) struct BlasState {
    pub(super) built: bool,
    pub(super) generation: u64,
    pub(super) last_shape: Option<BlasGeometryShape>,
    pub(super) compact: CompactState,
}

#[derive(Debug)]
pub(super) struct BlasRaw {
    pub(super) raw: Option<Obj<dyn MTLAccelerationStructure>>,
    pub(super) device_id: usize,
    pub(super) shared: Arc<Shared>,
    pub(super) sizes: wgpu::BlasGeometrySizeDescriptors,
    pub(super) flags: wgpu::AccelerationStructureFlags,
    pub(super) update_mode: wgpu::AccelerationStructureUpdateMode,
    pub(super) build_scratch_size: u64,
    pub(super) refit_scratch_size: u64,
    pub(super) compaction_buffer: Option<Arc<BufferRaw>>,
    pub(super) state: Mutex<BlasState>,
    pub(super) label: Box<str>,
}

impl BlasRaw {
    pub(super) fn is_valid(&self) -> bool { self.raw.is_some() }

    pub(super) fn gpu_resource_id(&self) -> Option<u64> {
        self.raw.as_ref().map(|r| r.gpuResourceID().to_raw())
    }
}

#[derive(Debug)]
pub(crate) struct MetalBlas {
    pub(super) raw: Arc<BlasRaw>,
}

#[derive(Debug, Default)]
pub(super) struct TlasState {
    pub(super) built: bool,
    pub(super) last_blas_ids: Option<Vec<u64>>,
    pub(super) dependencies: Vec<Arc<BlasRaw>>,
}

#[derive(Debug)]
pub(super) struct TlasRaw {
    pub(super) raw: Option<Obj<dyn MTLAccelerationStructure>>,
    pub(super) device_id: usize,
    pub(super) max_instances: u32,
    pub(super) flags: wgpu::AccelerationStructureFlags,
    pub(super) update_mode: wgpu::AccelerationStructureUpdateMode,
    pub(super) build_scratch_size: u64,
    pub(super) refit_scratch_size: u64,
    pub(super) state: Mutex<TlasState>,
    pub(super) label: Box<str>,
}

impl TlasRaw {
    pub(super) fn is_valid(&self) -> bool { self.raw.is_some() }

    fn snapshot_dependencies(&self) -> Option<Vec<Arc<BlasRaw>>> {
        let st = self.state.lock();
        st.built.then(|| st.dependencies.clone())
    }
}

#[derive(Debug)]
pub(crate) struct MetalTlas {
    pub(super) raw: Arc<TlasRaw>,
}

/// Residency set retained until the command buffer using it completes.
#[derive(Debug)]
struct KeptResidencySet(
    #[allow(dead_code, reason = "held to keep MTLResidencySet alive until CB completion")]
    Obj<dyn MTLResidencySet>,
);

send_sync!(BlasRaw, TlasRaw, KeptResidencySet);

impl BlasInterface for MetalBlas {
    fn prepare_compact_async(&self, callback: BlasCompactCallback) {
        let shared = &self.raw.shared;
        if !self.raw.is_valid() {
            shared.report(
                wgpu::ErrorFilter::Validation,
                format!("{}: cannot prepare invalid BLAS for compaction", self.raw.label),
            );
            callback(Err(wgpu::BlasAsyncError));
            return;
        }
        if !self.raw.flags.contains(wgpu::AccelerationStructureFlags::ALLOW_COMPACTION) {
            shared.report(
                wgpu::ErrorFilter::Validation,
                format!("{}: BLAS was created without ALLOW_COMPACTION", self.raw.label),
            );
            callback(Err(wgpu::BlasAsyncError));
            return;
        }
        let generation = {
            let mut st = self.raw.state.lock();
            if !st.built {
                drop(st);
                shared.report(
                    wgpu::ErrorFilter::Validation,
                    format!("{}: BLAS must be built before prepare_compaction_async", self.raw.label),
                );
                callback(Err(wgpu::BlasAsyncError));
                return;
            }
            match st.compact {
                CompactState::Idle => {
                    st.compact = CompactState::Waiting;
                    st.generation
                }
                CompactState::Waiting | CompactState::Ready { .. } => {
                    drop(st);
                    shared.report(
                        wgpu::ErrorFilter::Validation,
                        format!("{}: BLAS compaction is already prepared or in flight", self.raw.label),
                    );
                    callback(Err(wgpu::BlasAsyncError));
                    return;
                }
                CompactState::Compacted => {
                    drop(st);
                    shared.report(
                        wgpu::ErrorFilter::Validation,
                        format!("{}: BLAS is already compacted", self.raw.label),
                    );
                    callback(Err(wgpu::BlasAsyncError));
                    return;
                }
            }
        };
        shared.after_blas_compact(self.raw.clone(), generation, callback);
    }

    fn ready_for_compaction(&self) -> bool {
        self.raw.is_valid() && matches!(self.raw.state.lock().compact, CompactState::Ready { .. })
    }
}

impl TlasInterface for MetalTlas {}

/// Completes a queued `Blas::prepare_compaction_async` callback once GPU work has retired.
pub(super) fn finish_prepare_compact(
    blas: &BlasRaw,
    generation: u64,
    lost: bool,
    callback: BlasCompactCallback,
) {
    let result = {
        let mut st = blas.state.lock();
        if !matches!(st.compact, CompactState::Waiting) || st.generation != generation {
            Err(wgpu::BlasAsyncError)
        } else if lost {
            st.compact = CompactState::Idle;
            Err(wgpu::BlasAsyncError)
        } else if let Some(buf) = &blas.compaction_buffer {
            let size = u64::from(buf.read_u32(0));
            st.compact = CompactState::Ready { size };
            Ok(())
        } else {
            st.compact = CompactState::Idle;
            Err(wgpu::BlasAsyncError)
        }
    };
    callback(result);
}

pub(super) fn try_attribute_format(format: wgpu::VertexFormat) -> Option<MTLAttributeFormat> {
    match format {
        wgpu::VertexFormat::Float32x3 => Some(MTLAttributeFormat::Float3),
        wgpu::VertexFormat::Float32x2 => Some(MTLAttributeFormat::Float2),
        wgpu::VertexFormat::Float16x2 => Some(MTLAttributeFormat::Half2),
        wgpu::VertexFormat::Float16x4 => Some(MTLAttributeFormat::Half4),
        wgpu::VertexFormat::Snorm16x2 => Some(MTLAttributeFormat::Short2Normalized),
        wgpu::VertexFormat::Snorm16x4 => Some(MTLAttributeFormat::Short4Normalized),
        _ => None,
    }
}

pub(super) fn map_index_type(format: wgpu::IndexFormat) -> MTLIndexType {
    match format {
        wgpu::IndexFormat::Uint16 => MTLIndexType::UInt16,
        wgpu::IndexFormat::Uint32 => MTLIndexType::UInt32,
    }
}

pub(super) fn mtl_usage(
    flags: wgpu::AccelerationStructureFlags,
    extended: bool,
) -> MTLAccelerationStructureUsage {
    let mut usage = MTLAccelerationStructureUsage::None;
    if flags.contains(wgpu::AccelerationStructureFlags::ALLOW_UPDATE) {
        usage |= MTLAccelerationStructureUsage::Refit;
    }
    if flags.contains(wgpu::AccelerationStructureFlags::PREFER_FAST_BUILD) {
        usage |= MTLAccelerationStructureUsage::PreferFastBuild;
    }
    if extended {
        usage |= MTLAccelerationStructureUsage::ExtendedLimits;
    }
    usage
}

fn needs_extended_limits(sizes: &wgpu::BlasGeometrySizeDescriptors) -> bool {
    match sizes {
        wgpu::BlasGeometrySizeDescriptors::Triangles { descriptors } => descriptors.iter().any(|d| {
            d.vertex_count > STANDARD_MAX_PRIMITIVES
                || d.index_count.is_some_and(|c| c / 3 > STANDARD_MAX_PRIMITIVES)
        }),
        wgpu::BlasGeometrySizeDescriptors::AABBs { descriptors } => {
            descriptors.iter().any(|d| d.primitive_count > STANDARD_MAX_PRIMITIVES)
        }
    }
}

fn invalid_blas(
    shared: &Arc<Shared>,
    label: &str,
    desc: &wgpu::CreateBlasDescriptor<'_>,
    sizes: wgpu::BlasGeometrySizeDescriptors,
) -> (Option<u64>, DispatchBlas) {
    let raw = Arc::new(BlasRaw {
        raw: None,
        device_id: shared.device_id(),
        shared: shared.clone(),
        sizes,
        flags: desc.flags,
        update_mode: desc.update_mode,
        build_scratch_size: 0,
        refit_scratch_size: 0,
        compaction_buffer: None,
        state: Mutex::new(BlasState::default()),
        label: Box::from(label),
    });
    (None, DispatchBlas::custom(MetalBlas { raw }))
}

fn invalid_tlas(shared: &Arc<Shared>, label: &str, desc: &wgpu::CreateTlasDescriptor<'_>) -> DispatchTlas {
    let raw = Arc::new(TlasRaw {
        raw: None,
        device_id: shared.device_id(),
        max_instances: desc.max_instances,
        flags: desc.flags,
        update_mode: desc.update_mode,
        build_scratch_size: 0,
        refit_scratch_size: 0,
        state: Mutex::new(TlasState::default()),
        label: Box::from(label),
    });
    DispatchTlas::custom(MetalTlas { raw })
}

fn alloc_as(shared: &Shared, size: u64, label: &str) -> Option<Obj<dyn MTLAccelerationStructure>> {
    #[cfg(test)]
    if shared.take_fault(super::device::fault::ACCELERATION_STRUCTURE) {
        return None;
    }
    let alloc_size = usize::try_from(size.max(1)).ok()?;
    let raw = autoreleasepool(|_| shared.device.newAccelerationStructureWithSize(alloc_size))?;
    #[cfg(debug_assertions)]
    raw.setLabel(Some(&NSString::from_str(label)));
    #[cfg(not(debug_assertions))]
    let _ = label;
    Some(raw)
}

fn blas_size_descriptor(
    flags: wgpu::AccelerationStructureFlags,
    sizes: &wgpu::BlasGeometrySizeDescriptors,
    zero_buf: &ProtocolObject<dyn MTLBuffer>,
) -> Retained<MTLAccelerationStructureDescriptor> {
    let extended = needs_extended_limits(sizes);
    let prim = MTLPrimitiveAccelerationStructureDescriptor::new();
    let geos: Vec<Retained<MTLAccelerationStructureGeometryDescriptor>> = match sizes {
        wgpu::BlasGeometrySizeDescriptors::Triangles { descriptors } => descriptors
            .iter()
            .map(|d| {
                let g = MTLAccelerationStructureTriangleGeometryDescriptor::new();
                if let (Some(ic), Some(ifmt)) = (d.index_count, d.index_format) {
                    g.setIndexBuffer(Some(zero_buf));
                    // SAFETY: offset 0 is in bounds of `zero_buf`, used only for Metal size query.
                    unsafe { g.setIndexBufferOffset(0) };
                    g.setIndexType(map_index_type(ifmt));
                    g.setTriangleCount((ic / 3) as usize);
                } else {
                    g.setTriangleCount((d.vertex_count / 3) as usize);
                }
                g.setVertexBuffer(Some(zero_buf));
                // SAFETY: offset 0 is in bounds of `zero_buf`, used only for Metal size query.
                unsafe { g.setVertexBufferOffset(0) };
                g.setVertexStride(0);
                if let Some(afmt) = try_attribute_format(d.vertex_format) {
                    g.setVertexFormat(afmt);
                }
                if flags.contains(wgpu::AccelerationStructureFlags::USE_TRANSFORM) {
                    // SAFETY: `zero_buf` is valid for the duration of the synchronous size query.
                    unsafe {
                        g.setTransformationMatrixBuffer(Some(zero_buf));
                        g.setTransformationMatrixBufferOffset(0);
                    }
                }
                g.setOpaque(d.flags.contains(wgpu::AccelerationStructureGeometryFlags::OPAQUE));
                g.setAllowDuplicateIntersectionFunctionInvocation(
                    !d.flags.contains(wgpu::AccelerationStructureGeometryFlags::NO_DUPLICATE_ANY_HIT_INVOCATION),
                );
                g.into_super()
            })
            .collect(),
        wgpu::BlasGeometrySizeDescriptors::AABBs { descriptors } => descriptors
            .iter()
            .map(|d| {
                let g = MTLAccelerationStructureBoundingBoxGeometryDescriptor::new();
                g.setBoundingBoxBuffer(Some(zero_buf));
                g.setBoundingBoxCount(d.primitive_count as usize);
                // SAFETY: stride and offset 0 are used solely for Metal's synchronous size query.
                unsafe {
                    g.setBoundingBoxStride(wgpu::AABB_GEOMETRY_MIN_STRIDE as usize);
                    g.setBoundingBoxBufferOffset(0);
                }
                g.setOpaque(d.flags.contains(wgpu::AccelerationStructureGeometryFlags::OPAQUE));
                g.setAllowDuplicateIntersectionFunctionInvocation(
                    !d.flags.contains(wgpu::AccelerationStructureGeometryFlags::NO_DUPLICATE_ANY_HIT_INVOCATION),
                );
                g.into_super()
            })
            .collect(),
    };
    prim.setGeometryDescriptors(Some(&NSArray::from_retained_slice(&geos)));
    let desc: Retained<MTLAccelerationStructureDescriptor> = prim.into_super();
    desc.setUsage(mtl_usage(flags, extended));
    desc
}

pub(super) fn tlas_descriptor(
    flags: wgpu::AccelerationStructureFlags,
    instance_count: u32,
    instance_buf: &ProtocolObject<dyn MTLBuffer>,
) -> Retained<MTLAccelerationStructureDescriptor> {
    let inst = MTLInstanceAccelerationStructureDescriptor::new();
    inst.setInstanceDescriptorType(MTLAccelerationStructureInstanceDescriptorType::Indirect);
    inst.setInstanceCount(instance_count as usize);
    inst.setInstanceDescriptorBuffer(Some(instance_buf));
    // SAFETY: offset 0 is always aligned and within `instance_buf`.
    unsafe { inst.setInstanceDescriptorBufferOffset(0) };
    let desc: Retained<MTLAccelerationStructureDescriptor> = inst.into_super();
    desc.setUsage(mtl_usage(flags, instance_count > STANDARD_MAX_PRIMITIVES));
    desc
}

pub(super) fn create_blas(
    shared: &Arc<Shared>,
    desc: &wgpu::CreateBlasDescriptor<'_>,
    sizes: wgpu::BlasGeometrySizeDescriptors,
) -> (Option<u64>, DispatchBlas) {
    let label = desc.label.unwrap_or("BLAS");
    if let Err(msg) = validate_create_blas(shared.device_features, shared.ray_query_limits, desc, &sizes) {
        shared.report(wgpu::ErrorFilter::Validation, msg);
        return invalid_blas(shared, label, desc, sizes);
    }
    let Some(zero_buf) = shared.rt_zero_buffer() else {
        shared.report(wgpu::ErrorFilter::OutOfMemory, format!("{label}: Metal could not allocate RT helper buffer"));
        return invalid_blas(shared, label, desc, sizes);
    };
    let mtl_sizes = autoreleasepool(|_| {
        let mtl_desc = blas_size_descriptor(desc.flags, &sizes, &zero_buf.raw);
        shared.device.accelerationStructureSizesWithDescriptor(&mtl_desc)
    });
    let as_size = mtl_sizes.accelerationStructureSize as u64;
    let Some(raw) = alloc_as(shared, as_size, label) else {
        shared.report(wgpu::ErrorFilter::OutOfMemory, format!("{label}: Metal could not allocate {as_size}-byte BLAS"));
        return invalid_blas(shared, label, desc, sizes);
    };
    let compaction_buffer = if desc.flags.contains(wgpu::AccelerationStructureFlags::ALLOW_COMPACTION) {
        let Some(buf) = BufferRaw::new(shared, 8, Some("rune metal blas compaction size")) else {
            shared.report(
                wgpu::ErrorFilter::OutOfMemory,
                format!("{label}: Metal could not allocate compaction size buffer"),
            );
            return invalid_blas(shared, label, desc, sizes);
        };
        Some(Arc::new(buf))
    } else {
        None
    };
    let handle = raw.gpuResourceID().to_raw();
    let blas = Arc::new(BlasRaw {
        raw: Some(raw),
        device_id: shared.device_id(),
        shared: shared.clone(),
        sizes,
        flags: desc.flags,
        update_mode: desc.update_mode,
        build_scratch_size: mtl_sizes.buildScratchBufferSize as u64,
        refit_scratch_size: mtl_sizes.refitScratchBufferSize as u64,
        compaction_buffer,
        state: Mutex::new(BlasState::default()),
        label: Box::from(label),
    });
    (Some(handle), DispatchBlas::custom(MetalBlas { raw: blas }))
}

pub(super) fn create_tlas(shared: &Arc<Shared>, desc: &wgpu::CreateTlasDescriptor<'_>) -> DispatchTlas {
    let label = desc.label.unwrap_or("TLAS");
    if let Err(msg) = validate_create_tlas(shared.device_features, shared.ray_query_limits, desc) {
        shared.report(wgpu::ErrorFilter::Validation, msg);
        return invalid_tlas(shared, label, desc);
    }
    let Some(zero_buf) = shared.rt_zero_buffer() else {
        shared.report(wgpu::ErrorFilter::OutOfMemory, format!("{label}: Metal could not allocate RT helper buffer"));
        return invalid_tlas(shared, label, desc);
    };
    let mtl_sizes = autoreleasepool(|_| {
        let mtl_desc = tlas_descriptor(desc.flags, desc.max_instances, &zero_buf.raw);
        shared.device.accelerationStructureSizesWithDescriptor(&mtl_desc)
    });
    let as_size = mtl_sizes.accelerationStructureSize as u64;
    let Some(raw) = alloc_as(shared, as_size, label) else {
        shared.report(wgpu::ErrorFilter::OutOfMemory, format!("{label}: Metal could not allocate {as_size}-byte TLAS"));
        return invalid_tlas(shared, label, desc);
    };
    let tlas = Arc::new(TlasRaw {
        raw: Some(raw),
        device_id: shared.device_id(),
        max_instances: desc.max_instances,
        flags: desc.flags,
        update_mode: desc.update_mode,
        build_scratch_size: mtl_sizes.buildScratchBufferSize as u64,
        refit_scratch_size: mtl_sizes.refitScratchBufferSize as u64,
        state: Mutex::new(TlasState::default()),
        label: Box::from(label),
    });
    DispatchTlas::custom(MetalTlas { raw: tlas })
}

pub(super) fn compact_blas(shared: &Arc<Shared>, blas: &DispatchBlas) -> (Option<u64>, DispatchBlas) {
    let empty_desc = wgpu::CreateBlasDescriptor {
        label: Some("compacted BLAS"),
        flags: wgpu::AccelerationStructureFlags::empty(),
        update_mode: wgpu::AccelerationStructureUpdateMode::Build,
    };
    let empty_sizes = wgpu::BlasGeometrySizeDescriptors::Triangles { descriptors: Vec::new() };
    if let Err(msg) = crate::ray_query::require_feature(shared.device_features, "Queue::compact_blas") {
        shared.report(wgpu::ErrorFilter::Validation, msg);
        return invalid_blas(shared, "compacted BLAS", &empty_desc, empty_sizes);
    }
    let Some(src) = blas.as_custom::<MetalBlas>() else {
        shared.report(
            wgpu::ErrorFilter::Validation,
            "Queue::compact_blas: BLAS does not belong to Rune's Metal backend".into(),
        );
        return invalid_blas(shared, "compacted BLAS", &empty_desc, empty_sizes);
    };
    let src = &src.raw;
    if src.device_id != shared.device_id() || !src.is_valid() {
        shared.report(
            wgpu::ErrorFilter::Validation,
            format!("Queue::compact_blas: {} is invalid or belongs to another device", src.label),
        );
        return invalid_blas(shared, &src.label, &empty_desc, empty_sizes);
    }
    let (compacted_size, last_shape) = {
        let st = src.state.lock();
        let CompactState::Ready { size } = st.compact else {
            drop(st);
            shared.report(
                wgpu::ErrorFilter::Validation,
                format!("Queue::compact_blas: {} is not ready for compaction", src.label),
            );
            return invalid_blas(shared, &src.label, &empty_desc, empty_sizes);
        };
        (size, st.last_shape.clone())
    };
    let new_label = format!("{} (compacted)", src.label);
    let Some(dst_raw) = alloc_as(shared, compacted_size, &new_label) else {
        shared.report(
            wgpu::ErrorFilter::OutOfMemory,
            format!("{new_label}: Metal could not allocate {compacted_size}-byte compacted BLAS"),
        );
        return invalid_blas(shared, &new_label, &empty_desc, empty_sizes);
    };
    let handle = dst_raw.gpuResourceID().to_raw();
    let dst = Arc::new(BlasRaw {
        raw: Some(dst_raw),
        device_id: shared.device_id(),
        shared: shared.clone(),
        sizes: src.sizes.clone(),
        flags: src.flags & !wgpu::AccelerationStructureFlags::ALLOW_COMPACTION,
        update_mode: src.update_mode,
        build_scratch_size: src.build_scratch_size,
        refit_scratch_size: src.refit_scratch_size,
        compaction_buffer: None,
        state: Mutex::new(BlasState {
            built: true,
            generation: 1,
            last_shape,
            compact: CompactState::Compacted,
        }),
        label: Box::from(new_label.as_str()),
    });
    let (Some(src_mtl), Some(dst_mtl)) = (src.raw.as_ref(), dst.raw.as_ref()) else {
        return invalid_blas(shared, &new_label, &empty_desc, empty_sizes);
    };
    let ok = shared.submit_accel_command(
        |enc| enc.copyAndCompactAccelerationStructure_toAccelerationStructure(src_mtl, dst_mtl),
        [src.clone() as Arc<dyn Any + Send + Sync>, dst.clone() as Arc<dyn Any + Send + Sync>],
    );
    if !ok {
        return invalid_blas(shared, &new_label, &empty_desc, empty_sizes);
    }
    (Some(handle), DispatchBlas::custom(MetalBlas { raw: dst }))
}

/// Attaches a committed `MTLResidencySet` containing `deps` to `cb` on macOS 15+ / iOS 18+.
pub(super) fn attach_residency_set(
    shared: &Shared,
    cb: &ProtocolObject<dyn MTLCommandBuffer>,
    deps: &mut Vec<Arc<BlasRaw>>,
    keep: &mut Keep,
) {
    if deps.is_empty() {
        return;
    }
    let built = autoreleasepool(|_| {
        let desc = MTLResidencySetDescriptor::new();
        // SAFETY: `deps.len()` is a valid allocation count hint.
        unsafe { desc.setInitialCapacity(deps.len()) };
        #[cfg(debug_assertions)]
        desc.setLabel(Some(&NSString::from_str("rune metal rt residency")));
        shared.device.newResidencySetWithDescriptor_error(&desc)
    });
    match built {
        Ok(set) => {
            for dep in deps.iter() {
                if let Some(raw) = dep.raw.as_ref() {
                    set.addAllocation(ProtocolObject::from_ref(&**raw));
                }
            }
            set.commit();
            cb.useResidencySet(&set);
            keep.push(Arc::new(KeptResidencySet(set)));
            keep.extend(deps.drain(..).map(|d| d as Arc<dyn Any + Send + Sync>));
        }
        Err(err) => {
            deps.clear();
            shared.report(
                wgpu::ErrorFilter::OutOfMemory,
                format!("Metal could not create MTLResidencySet: {}", err.localizedDescription()),
            );
        }
    }
}

/// Binds a group's render-stage acceleration structures and ensures referenced BLASes stay resident
/// (via `MTLResidencySet` on macOS 15+ or `useResource:usage:stages:` on macOS 13–14).
pub(super) fn apply_render(
    rec: &Mutex<Rec>,
    enc: &Obj<dyn MTLRenderCommandEncoder>,
    group: &GroupRaw,
    bases: &[Counts; 3],
    keep: &mut Keep,
    vertex_clobbered: &mut u8,
) -> bool {
    if group.tlas_uses.is_empty() {
        return true;
    }
    let use_residency_set = rec.lock().shared().use_residency_set();
    for (vis, tlas) in &group.tlas_uses {
        if !vis.intersects(wgpu::ShaderStages::VERTEX | wgpu::ShaderStages::FRAGMENT) {
            continue;
        }
        let Some(deps) = tlas.snapshot_dependencies() else {
            let shared = rec.lock().shared_arc();
            shared.report(
                wgpu::ErrorFilter::Validation,
                format!("{}: TLAS must be built before binding in a render pass", tlas.label),
            );
            return false;
        };
        if !deps.is_empty() {
            if use_residency_set {
                rec.lock().add_rt_dependencies(&deps);
            } else {
                let mut stages = MTLRenderStages::empty();
                if vis.contains(wgpu::ShaderStages::VERTEX) { stages |= MTLRenderStages::Vertex; }
                if vis.contains(wgpu::ShaderStages::FRAGMENT) { stages |= MTLRenderStages::Fragment; }
                for dep in &deps {
                    if let Some(raw) = dep.raw.as_ref() {
                        enc.useResource_usage_stages(ProtocolObject::from_ref(&**raw), MTLResourceUsage::Read, stages);
                    }
                }
            }
            keep.extend(deps.into_iter().map(|d| d as Arc<dyn Any + Send + Sync>));
        }
    }
    for (s, binds) in group.stages[..2].iter().enumerate() {
        let base = bases[s].buffers;
        for (slot, tlas) in &binds.acceleration_structures {
            let Some(raw) = tlas.raw.as_ref() else { return false };
            let at = usize::from(base + slot);
            // SAFETY: `at` matches the compiled pipeline layout slot and `tlas` is retained via `group` in `keep`.
            unsafe {
                if s == 0 {
                    enc.setVertexAccelerationStructure_atBufferIndex(Some(&**raw), at);
                    note_vertex_slot_clobber(at, vertex_clobbered);
                } else {
                    enc.setFragmentAccelerationStructure_atBufferIndex(Some(&**raw), at);
                }
            }
        }
    }
    true
}

/// Binds a group's compute-stage acceleration structures and ensures referenced BLASes stay resident
/// (via `MTLResidencySet` on macOS 15+ or `useResource:usage:` on macOS 13–14).
pub(super) fn apply_compute(
    rec: &Mutex<Rec>,
    enc: &Obj<dyn MTLComputeCommandEncoder>,
    group: &GroupRaw,
    base_buffers: u8,
    keep: &mut Keep,
) -> bool {
    if group.tlas_uses.is_empty() {
        return true;
    }
    let use_residency_set = rec.lock().shared().use_residency_set();
    for (vis, tlas) in &group.tlas_uses {
        if !vis.contains(wgpu::ShaderStages::COMPUTE) {
            continue;
        }
        let Some(deps) = tlas.snapshot_dependencies() else {
            let shared = rec.lock().shared_arc();
            shared.report(
                wgpu::ErrorFilter::Validation,
                format!("{}: TLAS must be built before binding in a compute pass", tlas.label),
            );
            return false;
        };
        if !deps.is_empty() {
            if use_residency_set {
                rec.lock().add_rt_dependencies(&deps);
            } else {
                for dep in &deps {
                    if let Some(raw) = dep.raw.as_ref() {
                        enc.useResource_usage(ProtocolObject::from_ref(&**raw), MTLResourceUsage::Read);
                    }
                }
            }
            keep.extend(deps.into_iter().map(|d| d as Arc<dyn Any + Send + Sync>));
        }
    }
    for (slot, tlas) in &group.stages[COMPUTE].acceleration_structures {
        let Some(raw) = tlas.raw.as_ref() else { return false };
        let at = usize::from(base_buffers + slot);
        // SAFETY: `at` matches the compiled pipeline layout slot and `tlas` is retained via `group` in `keep`.
        unsafe { enc.setAccelerationStructure_atBufferIndex(Some(&**raw), at) };
    }
    true
}