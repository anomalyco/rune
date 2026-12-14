//! Acceleration-structure build/refit encoding (`MTLAccelerationStructureCommandEncoder`),
//! `mark_acceleration_structures_built`, and Naga shader capability/layout validation.

#![allow(unsafe_code)]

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
    MTLAccelerationStructureBoundingBoxGeometryDescriptor, MTLAccelerationStructureCommandEncoder,
    MTLAccelerationStructureDescriptor, MTLAccelerationStructureGeometryDescriptor,
    MTLAccelerationStructureTriangleGeometryDescriptor, MTLBuffer, MTLCommandEncoder, MTLDevice,
    MTLPrimitiveAccelerationStructureDescriptor, MTLResourceOptions, MTLResourceUsage,
};
use rune_core::HashSet;
#[cfg(feature = "metal-wgsl-compiler")]
use wgpu::naga::{self, valid::{Capabilities, ValidationFlags, Validator}};

use crate::ray_query::{
    BlasGeometryShape, BufferInfo, STANDARD_MAX_PRIMITIVES, TriangleBuildCheck, align_scratch_size,
    can_refit_blas, can_refit_tlas, encode_indirect_instance_descriptor,
    validate_aabb_geometry_build, validate_tlas_instance, validate_triangle_geometry_build,
};
use super::{
    BlasRaw, CompactState, MetalBlas, MetalTlas, TlasRaw, map_index_type, mtl_usage,
    tlas_descriptor, try_attribute_format,
};
use super::super::encode::MetalEncoder;
#[cfg(feature = "metal-wgsl-compiler")]
use super::super::layout::LayoutRaw;
use super::super::resource::{BufferRaw, MetalBuffer};
use super::super::{Obj, Shared, send_sync};

/// GPU-private scratch buffer kept alive until the command buffer retires.
#[derive(Debug)]
struct ScratchBuffer(Obj<dyn MTLBuffer>);
send_sync!(ScratchBuffer);

fn alloc_scratch(shared: &Shared, size: u64) -> Option<ScratchBuffer> {
    let len = usize::try_from(size.max(4)).ok()?;
    let raw = autoreleasepool(|_| {
        shared.device.newBufferWithLength_options(len, MTLResourceOptions::StorageModePrivate)
    })?;
    #[cfg(debug_assertions)]
    raw.setLabel(Some(&NSString::from_str("rune metal rt scratch")));
    Some(ScratchBuffer(raw))
}

pub(in super::super) fn mark_built<'a>(
    encoder: &MetalEncoder,
    blases: &mut dyn Iterator<Item = &'a wgpu::Blas>,
    tlases: &mut dyn Iterator<Item = &'a wgpu::Tlas>,
) {
    let shared = encoder.shared_arc();
    let device_id = shared.device_id();
    if let Err(msg) = crate::ray_query::require_feature(shared.device_features, "mark_acceleration_structures_built") {
        shared.report(wgpu::ErrorFilter::Validation, msg);
        return;
    }
    for blas in blases {
        let Some(mb) = blas.as_custom::<MetalBlas>() else {
            shared.report(
                wgpu::ErrorFilter::Validation,
                "mark_acceleration_structures_built: BLAS does not belong to Rune's Metal backend".into(),
            );
            return;
        };
        if mb.raw.device_id != device_id || !mb.raw.is_valid() {
            shared.report(
                wgpu::ErrorFilter::Validation,
                format!("mark_acceleration_structures_built: {} is invalid or belongs to another device", mb.raw.label),
            );
            return;
        }
        let mut st = mb.raw.state.lock();
        st.built = true;
        st.generation = st.generation.wrapping_add(1);
    }
    for tlas in tlases {
        let Some(mt) = tlas.as_custom::<MetalTlas>() else {
            shared.report(
                wgpu::ErrorFilter::Validation,
                "mark_acceleration_structures_built: TLAS does not belong to Rune's Metal backend".into(),
            );
            return;
        };
        if mt.raw.device_id != device_id || !mt.raw.is_valid() {
            shared.report(
                wgpu::ErrorFilter::Validation,
                format!("mark_acceleration_structures_built: {} is invalid or belongs to another device", mt.raw.label),
            );
            return;
        }
        let mut deps = Vec::new();
        // Trusted internal `Arc` addresses: Fx-hash instead of SipHash.
        let mut seen = HashSet::default();
        for inst in tlas.get().iter().flatten() {
            let Some(ib) = inst.blas_as_custom::<MetalBlas>() else {
                shared.report(
                    wgpu::ErrorFilter::Validation,
                    format!("mark_acceleration_structures_built: {} references a non-Metal BLAS", mt.raw.label),
                );
                return;
            };
            if ib.raw.device_id != device_id || !ib.raw.is_valid() {
                shared.report(
                    wgpu::ErrorFilter::Validation,
                    format!("mark_acceleration_structures_built: {} references an invalid BLAS", mt.raw.label),
                );
                return;
            }
            if seen.insert(Arc::as_ptr(&ib.raw).addr()) {
                deps.push(ib.raw.clone());
            }
        }
        let mut st = mt.raw.state.lock();
        st.built = true;
        st.dependencies = deps;
    }
}

struct PreparedBlas {
    blas: Arc<BlasRaw>,
    desc: Retained<MTLAccelerationStructureDescriptor>,
    refit: bool,
    scratch_offset: u64,
    shape: BlasGeometryShape,
    keep: Vec<Arc<dyn Any + Send + Sync>>,
}

struct PreparedTlas {
    tlas: Arc<TlasRaw>,
    desc: Retained<MTLAccelerationStructureDescriptor>,
    refit: bool,
    scratch_offset: u64,
    blas_ids: Vec<u64>,
    dependencies: Vec<Arc<BlasRaw>>,
    keep: Vec<Arc<dyn Any + Send + Sync>>,
}

fn resolve_input_buffer(
    buffer: &wgpu::Buffer,
    device_id: usize,
    label: &str,
    role: &str,
) -> Result<(Arc<BufferRaw>, BufferInfo), String> {
    let mb = buffer.as_custom::<MetalBuffer>().ok_or_else(|| {
        format!("{label}: {role} buffer does not belong to Rune's Metal backend")
    })?;
    if mb.shared.device_id() != device_id {
        return Err(format!("{label}: {role} buffer belongs to another device"));
    }
    let raw = mb.store.current().ok_or_else(|| format!("{label}: {role} buffer is invalid"))?;
    let info = BufferInfo { size: mb.store.size(), usage: mb.usage };
    Ok((raw, info))
}

fn prepare_blas_entry(
    entry: &wgpu::BlasBuildEntry<'_>,
    device_id: usize,
    scratch_cursor: &mut u64,
) -> Result<PreparedBlas, String> {
    let mb = entry.blas.as_custom::<MetalBlas>().ok_or_else(|| {
        "build_acceleration_structures: BLAS does not belong to Rune's Metal backend".to_owned()
    })?;
    let blas = &mb.raw;
    if blas.device_id != device_id || !blas.is_valid() {
        return Err(format!("{}: BLAS is invalid or belongs to another device", blas.label));
    }
    let mut keep: Vec<Arc<dyn Any + Send + Sync>> = vec![blas.clone()];
    let (geos, shape, extended): (
        Vec<Retained<MTLAccelerationStructureGeometryDescriptor>>,
        BlasGeometryShape,
        bool,
    ) = match (&blas.sizes, &entry.geometry) {
        (
            wgpu::BlasGeometrySizeDescriptors::Triangles { descriptors: created },
            wgpu::BlasGeometries::TriangleGeometries(geometries),
        ) => {
            if geometries.len() > created.len() {
                return Err(format!(
                    "{}: {} triangle geometries exceed creation count {}",
                    blas.label, geometries.len(), created.len(),
                ));
            }
            let mut out = Vec::with_capacity(geometries.len());
            let mut counts = Vec::with_capacity(geometries.len());
            let mut ext = false;
            for (i, g) in geometries.iter().enumerate() {
                let (vraw, vinfo) = resolve_input_buffer(g.vertex_buffer, device_id, &blas.label, "vertex")?;
                let ibuf = match g.index_buffer {
                    Some(b) => Some(resolve_input_buffer(b, device_id, &blas.label, "index")?),
                    None => None,
                };
                let tbuf = match g.transform_buffer {
                    Some(b) => Some(resolve_input_buffer(b, device_id, &blas.label, "transform")?),
                    None => None,
                };
                let valid = validate_triangle_geometry_build(&TriangleBuildCheck {
                    blas_flags: blas.flags,
                    created: &created[i],
                    build: g.size,
                    vertex_buf: vinfo,
                    first_vertex: g.first_vertex,
                    vertex_stride: g.vertex_stride,
                    index_buf: ibuf.as_ref().map(|(_, info)| *info),
                    first_index: g.first_index,
                    transform_buf: tbuf.as_ref().map(|(_, info)| *info),
                    transform_offset: g.transform_buffer_offset,
                    geometry_index: i,
                    label: &blas.label,
                })?;
                ext |= valid.triangle_count > STANDARD_MAX_PRIMITIVES;
                let mtl_geo = MTLAccelerationStructureTriangleGeometryDescriptor::new();
                mtl_geo.setVertexBuffer(Some(&vraw.raw));
                // SAFETY: `valid.vertex_offset` and range were bounds-checked against `vinfo.size`.
                unsafe { mtl_geo.setVertexBufferOffset(valid.vertex_offset as usize) };
                mtl_geo.setVertexStride(valid.vertex_stride as usize);
                let afmt = try_attribute_format(g.size.vertex_format).ok_or_else(|| {
                    format!("{}: unsupported BLAS vertex format {:?}", blas.label, g.size.vertex_format)
                })?;
                mtl_geo.setVertexFormat(afmt);
                mtl_geo.setTriangleCount(valid.triangle_count as usize);
                keep.push(vraw);
                if let (Some((iraw, _)), Some(ioff), Some(ifmt)) = (ibuf, valid.index_offset, valid.index_format) {
                    mtl_geo.setIndexBuffer(Some(&iraw.raw));
                    // SAFETY: `ioff` and index range were bounds-checked against `ibuf.size`.
                    unsafe { mtl_geo.setIndexBufferOffset(ioff as usize) };
                    mtl_geo.setIndexType(map_index_type(ifmt));
                    keep.push(iraw);
                }
                if let (Some((traw, _)), Some(toff)) = (tbuf, valid.transform_offset) {
                    // SAFETY: `traw` is kept alive in `keep` and `toff` + 48 was bounds-checked.
                    unsafe {
                        mtl_geo.setTransformationMatrixBuffer(Some(&traw.raw));
                        mtl_geo.setTransformationMatrixBufferOffset(toff as usize);
                    }
                    keep.push(traw);
                }
                mtl_geo.setOpaque(g.size.flags.contains(wgpu::AccelerationStructureGeometryFlags::OPAQUE));
                mtl_geo.setAllowDuplicateIntersectionFunctionInvocation(
                    !g.size.flags.contains(wgpu::AccelerationStructureGeometryFlags::NO_DUPLICATE_ANY_HIT_INVOCATION),
                );
                counts.push((valid.triangle_count, g.size.flags));
                out.push(mtl_geo.into_super());
            }
            (out, BlasGeometryShape::Triangles(counts), ext)
        }
        (
            wgpu::BlasGeometrySizeDescriptors::AABBs { descriptors: created },
            wgpu::BlasGeometries::AabbGeometries(geometries),
        ) => {
            if geometries.len() > created.len() {
                return Err(format!(
                    "{}: {} AABB geometries exceed creation count {}",
                    blas.label, geometries.len(), created.len(),
                ));
            }
            let mut out = Vec::with_capacity(geometries.len());
            let mut counts = Vec::with_capacity(geometries.len());
            let mut ext = false;
            for (i, g) in geometries.iter().enumerate() {
                let (araw, ainfo) = resolve_input_buffer(g.aabb_buffer, device_id, &blas.label, "AABB")?;
                let valid = validate_aabb_geometry_build(
                    &created[i],
                    g.size,
                    ainfo,
                    g.stride,
                    g.primitive_offset,
                    i,
                    &blas.label,
                )?;
                ext |= valid.primitive_count > STANDARD_MAX_PRIMITIVES;
                let mtl_geo = MTLAccelerationStructureBoundingBoxGeometryDescriptor::new();
                mtl_geo.setBoundingBoxBuffer(Some(&araw.raw));
                mtl_geo.setBoundingBoxCount(valid.primitive_count as usize);
                // SAFETY: `valid.stride` and `valid.byte_offset` were alignment- and bounds-checked.
                unsafe {
                    mtl_geo.setBoundingBoxStride(valid.stride as usize);
                    mtl_geo.setBoundingBoxBufferOffset(valid.byte_offset as usize);
                }
                mtl_geo.setOpaque(g.size.flags.contains(wgpu::AccelerationStructureGeometryFlags::OPAQUE));
                mtl_geo.setAllowDuplicateIntersectionFunctionInvocation(
                    !g.size.flags.contains(wgpu::AccelerationStructureGeometryFlags::NO_DUPLICATE_ANY_HIT_INVOCATION),
                );
                keep.push(araw);
                counts.push((valid.primitive_count, g.size.flags));
                out.push(mtl_geo.into_super());
            }
            (out, BlasGeometryShape::Aabbs(counts), ext)
        }
        _ => return Err(format!("{}: BLAS build geometry kind does not match creation descriptor", blas.label)),
    };

    let (refit, is_compacted) = {
        let st = blas.state.lock();
        let prev = st.built.then_some(st.last_shape.as_ref()).flatten();
        (can_refit_blas(blas.flags, blas.update_mode, prev, &shape), matches!(st.compact, CompactState::Compacted))
    };
    if is_compacted && !refit {
        return Err(format!("{}: cannot full-rebuild a compacted BLAS; create a new BLAS instead", blas.label));
    }

    let scratch_req = if refit { blas.refit_scratch_size } else { blas.build_scratch_size };
    let aligned = align_scratch_size(scratch_req).ok_or_else(|| format!("{}: scratch size overflow", blas.label))?;
    let scratch_offset = *scratch_cursor;
    *scratch_cursor = scratch_cursor
        .checked_add(aligned)
        .ok_or_else(|| format!("{}: total scratch size overflow", blas.label))?;

    let prim = MTLPrimitiveAccelerationStructureDescriptor::new();
    prim.setGeometryDescriptors(Some(&NSArray::from_retained_slice(&geos)));
    let desc: Retained<MTLAccelerationStructureDescriptor> = prim.into_super();
    desc.setUsage(mtl_usage(blas.flags, extended));
    if let Some(cbuf) = &blas.compaction_buffer {
        keep.push(cbuf.clone());
    }
    Ok(PreparedBlas { blas: blas.clone(), desc, refit, scratch_offset, shape, keep })
}

fn prepare_tlas_entry(
    shared: &Shared,
    tlas: &wgpu::Tlas,
    device_id: usize,
    building_blases: &HashSet<usize>,
    scratch_cursor: &mut u64,
) -> Result<PreparedTlas, String> {
    let mt = tlas.as_custom::<MetalTlas>().ok_or_else(|| {
        "build_acceleration_structures: TLAS does not belong to Rune's Metal backend".to_owned()
    })?;
    let raw = &mt.raw;
    if raw.device_id != device_id || !raw.is_valid() {
        return Err(format!("{}: TLAS is invalid or belongs to another device", raw.label));
    }
    let mut bytes = Vec::new();
    let mut blas_ids = Vec::new();
    let mut dependencies = Vec::new();
    let mut seen_deps = HashSet::default();
    let mut count: u32 = 0;

    for inst in tlas.get().iter().flatten() {
        count = count.checked_add(1).ok_or_else(|| format!("{}: TLAS instance count overflow", raw.label))?;
        validate_tlas_instance(inst.custom_data, count, raw.max_instances, &raw.label)?;
        let ib = inst.blas_as_custom::<MetalBlas>().ok_or_else(|| {
            format!("{}: TLAS references a BLAS that does not belong to Rune's Metal backend", raw.label)
        })?;
        let br = &ib.raw;
        if br.device_id != device_id || !br.is_valid() {
            return Err(format!("{}: TLAS references an invalid or foreign-device BLAS ({})", raw.label, br.label));
        }
        let ptr = Arc::as_ptr(br).addr();
        if !building_blases.contains(&ptr) && !br.state.lock().built {
            return Err(format!("{}: TLAS references unbuilt BLAS {}", raw.label, br.label));
        }
        let blas_id = br
            .gpu_resource_id()
            .ok_or_else(|| format!("{}: BLAS {} missing GPU resource ID", raw.label, br.label))?;
        bytes.extend_from_slice(&encode_indirect_instance_descriptor(inst.transform, inst.mask, inst.custom_data, blas_id));
        blas_ids.push(blas_id);
        if seen_deps.insert(ptr) {
            dependencies.push(br.clone());
        }
    }

    let instance_buf: Arc<BufferRaw> = if bytes.is_empty() {
        shared.rt_zero_buffer().ok_or_else(|| format!("{}: Metal could not allocate RT helper buffer", raw.label))?.clone()
    } else {
        Arc::new(
            BufferRaw::with_bytes(shared, &bytes, Some("rune metal tlas instances"))
                .ok_or_else(|| format!("{}: Metal could not allocate {}-byte TLAS instance buffer", raw.label, bytes.len()))?,
        )
    };

    let refit = {
        let st = raw.state.lock();
        let prev = st.built.then_some(st.last_blas_ids.as_deref()).flatten();
        can_refit_tlas(raw.flags, raw.update_mode, prev, &blas_ids)
    };
    let scratch_req = if refit { raw.refit_scratch_size } else { raw.build_scratch_size };
    let aligned = align_scratch_size(scratch_req).ok_or_else(|| format!("{}: scratch size overflow", raw.label))?;
    let scratch_offset = *scratch_cursor;
    *scratch_cursor = scratch_cursor
        .checked_add(aligned)
        .ok_or_else(|| format!("{}: total scratch size overflow", raw.label))?;

    let desc = tlas_descriptor(raw.flags, count, &instance_buf.raw);
    let mut keep: Vec<Arc<dyn Any + Send + Sync>> = Vec::with_capacity(dependencies.len() + 2);
    keep.push(raw.clone());
    keep.push(instance_buf);
    for dep in &dependencies {
        keep.push(dep.clone());
    }
    Ok(PreparedTlas { tlas: raw.clone(), desc, refit, scratch_offset, blas_ids, dependencies, keep })
}

pub(in super::super) fn encode_build<'a>(
    encoder: &MetalEncoder,
    blases: &mut dyn Iterator<Item = &'a wgpu::BlasBuildEntry<'a>>,
    tlases: &mut dyn Iterator<Item = &'a wgpu::Tlas>,
) {
    let shared = encoder.shared_arc();
    if let Err(msg) = crate::ray_query::require_feature(shared.device_features, "build_acceleration_structures") {
        shared.report(wgpu::ErrorFilter::Validation, msg);
        return;
    }
    let blas_list: Vec<&wgpu::BlasBuildEntry<'a>> = blases.collect();
    let tlas_list: Vec<&wgpu::Tlas> = tlases.collect();
    if blas_list.is_empty() && tlas_list.is_empty() {
        return;
    }

    let device_id = shared.device_id();
    let error = encoder.with_rec(|rec| -> Option<(wgpu::ErrorFilter, String)> {
        // Ensure a live command buffer first so `Shared::recording > 0` freezes in-place Store writes.
        if rec.pass_buffer().is_none() {
            return None;
        }
        let mut scratch_cursor = 0u64;
        let mut blas_plans = Vec::with_capacity(blas_list.len());
        let mut building_blases =
            HashSet::with_capacity_and_hasher(blas_list.len(), Default::default());
        for entry in &blas_list {
            match prepare_blas_entry(entry, device_id, &mut scratch_cursor) {
                Ok(plan) => {
                    building_blases.insert(Arc::as_ptr(&plan.blas).addr());
                    blas_plans.push(plan);
                }
                Err(msg) => return Some((wgpu::ErrorFilter::Validation, msg)),
            }
        }
        let mut tlas_plans = Vec::with_capacity(tlas_list.len());
        for tlas in &tlas_list {
            match prepare_tlas_entry(&shared, tlas, device_id, &building_blases, &mut scratch_cursor) {
                Ok(plan) => tlas_plans.push(plan),
                Err(msg) => return Some((wgpu::ErrorFilter::Validation, msg)),
            }
        }

        let (scratch_mtl, scratch_keep): (Obj<dyn MTLBuffer>, Arc<dyn Any + Send + Sync>) = if scratch_cursor > 0 {
            let Some(scratch) = alloc_scratch(&shared, scratch_cursor) else {
                return Some((
                    wgpu::ErrorFilter::OutOfMemory,
                    format!("build_acceleration_structures: Metal could not allocate {scratch_cursor}-byte scratch buffer"),
                ));
            };
            let raw = scratch.0.clone();
            (raw, Arc::new(scratch))
        } else {
            let Some(zero) = shared.rt_zero_buffer() else {
                return Some((
                    wgpu::ErrorFilter::OutOfMemory,
                    "build_acceleration_structures: Metal could not allocate RT helper buffer".into(),
                ));
            };
            (zero.raw.clone(), zero.clone())
        };

        let use_residency_set = shared.use_residency_set();
        if !blas_plans.is_empty() {
            let Some(cb) = rec.pass_buffer() else { return None };
            let Some(as_enc) = shared.accel_encoder(cb) else {
                rec.poison("Metal could not create an acceleration structure command encoder");
                return None;
            };
            for plan in &blas_plans {
                let Some(dst) = plan.blas.raw.as_ref() else { continue };
                if plan.refit {
                    // SAFETY: `dst` and `scratch_mtl` are kept alive in `rec.keep`, and `scratch_offset` is aligned and in bounds.
                    unsafe {
                        as_enc.refitAccelerationStructure_descriptor_destination_scratchBuffer_scratchBufferOffset(
                            dst,
                            &plan.desc,
                            Some(dst),
                            Some(&scratch_mtl),
                            plan.scratch_offset as usize,
                        );
                    }
                } else {
                    as_enc.buildAccelerationStructure_descriptor_scratchBuffer_scratchBufferOffset(
                        dst,
                        &plan.desc,
                        &scratch_mtl,
                        plan.scratch_offset as usize,
                    );
                }
                if let Some(cbuf) = &plan.blas.compaction_buffer {
                    as_enc.writeCompactedAccelerationStructureSize_toBuffer_offset(dst, &cbuf.raw, 0);
                }
            }
            as_enc.endEncoding();
        }

        if !tlas_plans.is_empty() {
            let Some(cb) = rec.pass_buffer() else { return None };
            let Some(as_enc) = shared.accel_encoder(cb) else {
                rec.poison("Metal could not create an acceleration structure command encoder");
                return None;
            };
            for plan in &tlas_plans {
                let Some(dst) = plan.tlas.raw.as_ref() else { continue };
                if use_residency_set {
                    rec.add_rt_dependencies(&plan.dependencies);
                } else {
                    for dep in &plan.dependencies {
                        if let Some(dep_raw) = dep.raw.as_ref() {
                            as_enc.useResource_usage(ProtocolObject::from_ref(&**dep_raw), MTLResourceUsage::Read);
                        }
                    }
                }
                if plan.refit {
                    // SAFETY: `dst`, `scratch_mtl`, and all referenced BLASes are kept alive in `rec.keep`.
                    unsafe {
                        as_enc.refitAccelerationStructure_descriptor_destination_scratchBuffer_scratchBufferOffset(
                            dst,
                            &plan.desc,
                            Some(dst),
                            Some(&scratch_mtl),
                            plan.scratch_offset as usize,
                        );
                    }
                } else {
                    as_enc.buildAccelerationStructure_descriptor_scratchBuffer_scratchBufferOffset(
                        dst,
                        &plan.desc,
                        &scratch_mtl,
                        plan.scratch_offset as usize,
                    );
                }
            }
            as_enc.endEncoding();
        }

        rec.keep.push(scratch_keep);
        for plan in blas_plans {
            let old_shape = {
                let mut st = plan.blas.state.lock();
                st.built = true;
                st.generation = st.generation.wrapping_add(1);
                let old = st.last_shape.replace(plan.shape);
                if !matches!(st.compact, CompactState::Compacted) {
                    st.compact = CompactState::Idle;
                }
                old
            };
            drop(old_shape);
            rec.keep.extend(plan.keep);
        }
        for plan in tlas_plans {
            let (old_ids, old_deps) = {
                let mut st = plan.tlas.state.lock();
                st.built = true;
                let old_ids = st.last_blas_ids.replace(plan.blas_ids);
                let old_deps = std::mem::replace(&mut st.dependencies, plan.dependencies);
                (old_ids, old_deps)
            };
            drop((old_ids, old_deps));
            rec.keep.extend(plan.keep);
        }
        None
    });

    if let Some((filter, msg)) = error {
        shared.report(filter, msg);
    }
}

/// Validates ray-query Naga capabilities and `acceleration_structure` layout parity for `ep_index`.
#[cfg(feature = "metal-wgsl-compiler")]
pub(in super::super) fn validate_stage_ray_query(
    module: &naga::Module,
    info: &naga::valid::ModuleInfo,
    source: &str,
    ep_name: &str,
    ep_index: usize,
    layout: &LayoutRaw,
    device_features: wgpu::Features,
) -> Result<(), String> {
    let ep_info = info.get_entry_point(ep_index);
    let mut uses_ray_query = module.types.iter().any(|(_, ty)| {
        matches!(ty.inner, naga::TypeInner::RayQuery { .. } | naga::TypeInner::AccelerationStructure { .. })
    });
    for (handle, var) in module.global_variables.iter() {
        if ep_info[handle].is_empty() { continue }
        let Some(br) = var.binding else { continue };
        let shader_as = match module.types[var.ty].inner {
            naga::TypeInner::AccelerationStructure { vertex_return } => Some(vertex_return),
            _ => None,
        };
        if let Some(vertex_return) = shader_as {
            uses_ray_query = true;
            crate::ray_query::require_binding_features(device_features, vertex_return, ep_name)?;
        }
        if let Some(entry) = layout.entry(br.group, br.binding) {
            let layout_as = match entry.ty {
                wgpu::BindingType::AccelerationStructure { vertex_return } => Some(vertex_return),
                _ => None,
            };
            if shader_as != layout_as {
                return Err(format!(
                    "{ep_name}: @group({}) @binding({}) acceleration_structure ({shader_as:?}) does not match pipeline layout ({layout_as:?})",
                    br.group, br.binding,
                ));
            }
        }
    }
    if uses_ray_query {
        let mut caps = Capabilities::all();
        caps.set(Capabilities::RAY_QUERY, device_features.contains(wgpu::Features::EXPERIMENTAL_RAY_QUERY));
        caps.set(
            Capabilities::RAY_HIT_VERTEX_POSITION,
            device_features.contains(wgpu::Features::EXPERIMENTAL_RAY_HIT_VERTEX_RETURN),
        );
        Validator::new(ValidationFlags::all(), caps)
            .validate(module)
            .map_err(|e| format!("{ep_name}: {}", e.emit_to_string(source)))?;
    }
    Ok(())
}