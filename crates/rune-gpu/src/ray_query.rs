//! Cross-platform capability limits, validation rules, refit eligibility, and Metal indirect
//! instance descriptor serialization for Rune's native Metal ray-query / acceleration-structure
//! implementation (`EXPERIMENTAL_RAY_QUERY`, `wgpu-hal` 30.0.1 parity).

#![forbid(unsafe_code)]
#![cfg_attr(not(any(test, all(target_vendor = "apple", feature = "metal-backend", feature = "metal-ray-query"))), allow(dead_code))]

use crate::features::MetalCapabilities;

/// Minimum MSL `(major, minor)` version required by Naga's MSL backend for
/// `metal::raytracing::intersection_query` (`RAY_QUERY`).
pub(crate) const RAY_QUERY_MIN_MSL: (u8, u8) = (2, 4);

/// Maximum primitives per BLAS geometry (`MTLAccelerationStructureUsage::ExtendedLimits`, matching
/// `wgpu-hal` 30.0.1 on Metal).
pub(crate) const MAX_BLAS_PRIMITIVE_COUNT: u32 = 1 << 28;

/// Maximum geometries per BLAS (matching `wgpu-hal` 30.0.1 on Metal).
pub(crate) const MAX_BLAS_GEOMETRY_COUNT: u32 = 1 << 24;

/// Maximum instances per TLAS (matching `wgpu-hal` 30.0.1 on Metal).
pub(crate) const MAX_TLAS_INSTANCE_COUNT: u32 = 1 << 24;

/// Metal buffer binding slots per shader stage (`31`), minus 2 reserved for immediates and
/// `_mslBufferSizes`, matching `wgpu-hal` 30.0.1's `MAX_USABLE_BUFFERS`.
pub(crate) const MAX_ACCELERATION_STRUCTURES_PER_SHADER_STAGE: u32 = 29;

/// Combined buffer + acceleration structure slots per shader stage (matching `wgpu-hal` 30.0.1).
#[cfg_attr(not(all(target_vendor = "apple", feature = "metal-backend")), allow(dead_code))]
pub(crate) const MAX_BUFFERS_AND_ACCELERATION_STRUCTURES_PER_SHADER_STAGE: u32 = 29;

/// Byte size of Metal's `MTLIndirectAccelerationStructureInstanceDescriptor` (48-byte
/// `MTLPackedFloat4x3` + 4×`u32` metadata + 8-byte `MTLResourceID`).
#[cfg_attr(not(any(test, all(target_vendor = "apple", feature = "metal-backend"))), allow(dead_code))]
pub(crate) const INDIRECT_INSTANCE_DESCRIPTOR_BYTES: usize = 72;

/// Byte size of a 3×4 affine transform matrix (`[f32; 12]`) in a BLAS transform buffer.
#[cfg_attr(not(any(test, all(target_vendor = "apple", feature = "metal-backend"))), allow(dead_code))]
pub(crate) const TRANSFORM_MATRIX_BYTES: u64 = 48;

/// Required byte alignment for AABB `primitive_offset` and `stride` (`wgpu` 30.0.1).
#[cfg_attr(not(any(test, all(target_vendor = "apple", feature = "metal-backend"))), allow(dead_code))]
pub(crate) const AABB_ALIGNMENT: u64 = 8;

/// Maximum 24-bit `TlasInstance::custom_data` value (`(1 << 24) - 1`).
#[cfg_attr(not(any(test, all(target_vendor = "apple", feature = "metal-backend"))), allow(dead_code))]
pub(crate) const MAX_TLAS_CUSTOM_DATA: u32 = (1 << 24) - 1;

/// Byte alignment applied to sub-allocations inside a shared acceleration-structure scratch buffer.
#[cfg_attr(not(any(test, all(target_vendor = "apple", feature = "metal-backend"))), allow(dead_code))]
pub(crate) const SCRATCH_BUFFER_ALIGNMENT: u64 = 256;

/// Primitive count threshold above which Metal requires `MTLAccelerationStructureUsage::ExtendedLimits`.
#[cfg_attr(not(all(target_vendor = "apple", feature = "metal-backend")), allow(dead_code))]
pub(crate) const STANDARD_MAX_PRIMITIVES: u32 = 1 << 24;

/// Active per-device acceleration-structure limits clamped to hardware capabilities.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct RayQueryLimits {
    pub(crate) max_blas_primitive_count: u32,
    pub(crate) max_blas_geometry_count: u32,
    pub(crate) max_tlas_instance_count: u32,
    pub(crate) max_acceleration_structures_per_shader_stage: u32,
}

impl RayQueryLimits {
    pub(crate) const ZERO: Self = Self {
        max_blas_primitive_count: 0,
        max_blas_geometry_count: 0,
        max_tlas_instance_count: 0,
        max_acceleration_structures_per_shader_stage: 0,
    };

    /// Clamps requested limits against hardware limits when `EXPERIMENTAL_RAY_QUERY` is enabled,
    /// or returns [`Self::ZERO`] when disabled.
    #[cfg_attr(not(any(test, all(target_vendor = "apple", feature = "metal-backend"))), allow(dead_code))]
    pub(crate) const fn clamp_for_device(
        required_features: wgpu::Features,
        requested: &wgpu::Limits,
        hw: Self,
    ) -> Self {
        if !required_features.contains(wgpu::Features::EXPERIMENTAL_RAY_QUERY) {
            return Self::ZERO;
        }
        Self {
            max_blas_primitive_count: min_u32(requested.max_blas_primitive_count, hw.max_blas_primitive_count),
            max_blas_geometry_count: min_u32(requested.max_blas_geometry_count, hw.max_blas_geometry_count),
            max_tlas_instance_count: min_u32(requested.max_tlas_instance_count, hw.max_tlas_instance_count),
            max_acceleration_structures_per_shader_stage: min_u32(
                requested.max_acceleration_structures_per_shader_stage,
                hw.max_acceleration_structures_per_shader_stage,
            ),
        }
    }
}

const fn min_u32(a: u32, b: u32) -> u32 {
    if a < b { a } else { b }
}

/// Whether a Metal device with `caps` supports `EXPERIMENTAL_RAY_QUERY` in both compute and render
/// shaders: requires `supportsRaytracing`, `supportsRaytracingFromRender`, and MSL >= 2.4.
pub(crate) const fn supports_ray_query(caps: MetalCapabilities) -> bool {
    caps.supports_raytracing
        && crate::msl_version::encode_msl_version(caps.msl_version)
            >= crate::msl_version::encode_msl_version(RAY_QUERY_MIN_MSL)
}

/// Adapter ray-query limits advertised for a Metal device with `caps`.
#[cfg_attr(not(any(test, all(target_vendor = "apple", feature = "metal-backend"))), allow(dead_code))]
pub(crate) const fn adapter_limits(caps: MetalCapabilities) -> RayQueryLimits {
    if supports_ray_query(caps) {
        RayQueryLimits {
            max_blas_primitive_count: MAX_BLAS_PRIMITIVE_COUNT,
            max_blas_geometry_count: MAX_BLAS_GEOMETRY_COUNT,
            max_tlas_instance_count: MAX_TLAS_INSTANCE_COUNT,
            max_acceleration_structures_per_shader_stage: MAX_ACCELERATION_STRUCTURES_PER_SHADER_STAGE,
        }
    } else {
        RayQueryLimits::ZERO
    }
}

/// Verifies `EXPERIMENTAL_RAY_QUERY` is enabled on the device.
#[cfg_attr(not(any(test, all(target_vendor = "apple", feature = "metal-backend"))), allow(dead_code))]
pub(crate) fn require_feature(device_features: wgpu::Features, label: &str) -> Result<(), String> {
    if !device_features.contains(wgpu::Features::EXPERIMENTAL_RAY_QUERY) {
        return Err(format!("{label}: requires Features::EXPERIMENTAL_RAY_QUERY"));
    }
    Ok(())
}

/// Verifies the features required for an `AccelerationStructure` binding (including optional
/// `vertex_return`).
#[cfg_attr(not(any(test, all(target_vendor = "apple", feature = "metal-backend"))), allow(dead_code))]
pub(crate) fn require_binding_features(
    device_features: wgpu::Features,
    vertex_return: bool,
    label: &str,
) -> Result<(), String> {
    require_feature(device_features, label)?;
    if vertex_return && !device_features.contains(wgpu::Features::EXPERIMENTAL_RAY_HIT_VERTEX_RETURN) {
        return Err(format!(
            "{label}: acceleration_structure<vertex_return> requires Features::EXPERIMENTAL_RAY_HIT_VERTEX_RETURN",
        ));
    }
    Ok(())
}

/// Validates a single `BindGroupLayoutEntry` for acceleration-structure feature gates.
#[cfg_attr(not(any(test, all(target_vendor = "apple", feature = "metal-backend"))), allow(dead_code))]
pub(crate) fn validate_bind_group_layout_entry(
    device_features: wgpu::Features,
    entry: &wgpu::BindGroupLayoutEntry,
    label: &str,
) -> Result<(), String> {
    if let wgpu::BindingType::AccelerationStructure { vertex_return } = entry.ty {
        require_binding_features(device_features, vertex_return, label)?;
    }
    Ok(())
}

/// Validates that total `BindingType::AccelerationStructure` entries per shader stage across
/// `groups` do not exceed `limits.max_acceleration_structures_per_shader_stage`.
#[cfg_attr(not(any(test, all(target_vendor = "apple", feature = "metal-backend"))), allow(dead_code))]
pub(crate) fn validate_pipeline_layout_as_counts<'a>(
    groups: impl IntoIterator<Item = &'a [wgpu::BindGroupLayoutEntry]>,
    limits: RayQueryLimits,
    label: &str,
) -> Result<(), String> {
    let stages = [
        (wgpu::ShaderStages::VERTEX, "vertex"),
        (wgpu::ShaderStages::FRAGMENT, "fragment"),
        (wgpu::ShaderStages::COMPUTE, "compute"),
    ];
    let mut counts = [0u32; 3];
    for entries in groups {
        for entry in entries {
            if !matches!(entry.ty, wgpu::BindingType::AccelerationStructure { .. }) {
                continue;
            }
            for (s, &(stage, _)) in stages.iter().enumerate() {
                if entry.visibility.contains(stage) {
                    counts[s] = counts[s].saturating_add(1);
                }
            }
        }
    }
    for (s, &(_, name)) in stages.iter().enumerate() {
        if counts[s] > limits.max_acceleration_structures_per_shader_stage {
            return Err(format!(
                "{label}: {name} stage uses {} acceleration structures, exceeding limit {}",
                counts[s], limits.max_acceleration_structures_per_shader_stage,
            ));
        }
    }
    Ok(())
}

/// Validates `Device::create_blas` arguments against device features and limits.
#[cfg_attr(not(any(test, all(target_vendor = "apple", feature = "metal-backend"))), allow(dead_code))]
pub(crate) fn validate_create_blas(
    device_features: wgpu::Features,
    limits: RayQueryLimits,
    desc: &wgpu::CreateBlasDescriptor<'_>,
    sizes: &wgpu::BlasGeometrySizeDescriptors,
) -> Result<(), String> {
    let label = desc.label.unwrap_or("BLAS");
    require_feature(device_features, label)?;
    if desc.flags.contains(wgpu::AccelerationStructureFlags::ALLOW_RAY_HIT_VERTEX_RETURN)
        && !device_features.contains(wgpu::Features::EXPERIMENTAL_RAY_HIT_VERTEX_RETURN)
    {
        return Err(format!(
            "{label}: ALLOW_RAY_HIT_VERTEX_RETURN requires Features::EXPERIMENTAL_RAY_HIT_VERTEX_RETURN",
        ));
    }
    match sizes {
        wgpu::BlasGeometrySizeDescriptors::Triangles { descriptors } => {
            if descriptors.len() > limits.max_blas_geometry_count as usize {
                return Err(format!(
                    "{label}: {} triangle geometries exceed max_blas_geometry_count ({})",
                    descriptors.len(),
                    limits.max_blas_geometry_count,
                ));
            }
            let allowed_formats = device_features.allowed_vertex_formats_for_blas();
            for (i, d) in descriptors.iter().enumerate() {
                if d.index_count.is_some() != d.index_format.is_some() {
                    return Err(format!(
                        "{label}: geometry {i} must provide both index_count and index_format or neither",
                    ));
                }
                if !allowed_formats.contains(&d.vertex_format) {
                    return Err(format!(
                        "{label}: geometry {i} vertex_format {:?} is not supported (allowed: {allowed_formats:?})",
                        d.vertex_format,
                    ));
                }
                if d.vertex_count > limits.max_blas_primitive_count {
                    return Err(format!(
                        "{label}: geometry {i} vertex_count {} exceeds max_blas_primitive_count ({})",
                        d.vertex_count, limits.max_blas_primitive_count,
                    ));
                }
                if let Some(ic) = d.index_count
                    && ic / 3 > limits.max_blas_primitive_count
                {
                    return Err(format!(
                        "{label}: geometry {i} index triangle count {} exceeds max_blas_primitive_count ({})",
                        ic / 3,
                        limits.max_blas_primitive_count,
                    ));
                }
            }
        }
        wgpu::BlasGeometrySizeDescriptors::AABBs { descriptors } => {
            if descriptors.len() > limits.max_blas_geometry_count as usize {
                return Err(format!(
                    "{label}: {} AABB geometries exceed max_blas_geometry_count ({})",
                    descriptors.len(),
                    limits.max_blas_geometry_count,
                ));
            }
            for (i, d) in descriptors.iter().enumerate() {
                if d.primitive_count > limits.max_blas_primitive_count {
                    return Err(format!(
                        "{label}: geometry {i} primitive_count {} exceeds max_blas_primitive_count ({})",
                        d.primitive_count, limits.max_blas_primitive_count,
                    ));
                }
            }
        }
    }
    Ok(())
}

/// Validates `Device::create_tlas` arguments against device features and limits.
#[cfg_attr(not(any(test, all(target_vendor = "apple", feature = "metal-backend"))), allow(dead_code))]
pub(crate) fn validate_create_tlas(
    device_features: wgpu::Features,
    limits: RayQueryLimits,
    desc: &wgpu::CreateTlasDescriptor<'_>,
) -> Result<(), String> {
    let label = desc.label.unwrap_or("TLAS");
    require_feature(device_features, label)?;
    if desc.flags.contains(wgpu::AccelerationStructureFlags::USE_TRANSFORM) {
        return Err(format!("{label}: AccelerationStructureFlags::USE_TRANSFORM is only valid on BLAS"));
    }
    if desc.flags.contains(wgpu::AccelerationStructureFlags::ALLOW_RAY_HIT_VERTEX_RETURN)
        && !device_features.contains(wgpu::Features::EXPERIMENTAL_RAY_HIT_VERTEX_RETURN)
    {
        return Err(format!(
            "{label}: ALLOW_RAY_HIT_VERTEX_RETURN requires Features::EXPERIMENTAL_RAY_HIT_VERTEX_RETURN",
        ));
    }
    if desc.max_instances > limits.max_tlas_instance_count {
        return Err(format!(
            "{label}: max_instances {} exceeds max_tlas_instance_count ({})",
            desc.max_instances, limits.max_tlas_instance_count,
        ));
    }
    Ok(())
}

/// Size and usage metadata of a buffer passed into a BLAS geometry build.
#[cfg_attr(not(any(test, all(target_vendor = "apple", feature = "metal-backend"))), allow(dead_code))]
#[derive(Clone, Copy, Debug)]
pub(crate) struct BufferInfo {
    pub(crate) size: u64,
    pub(crate) usage: wgpu::BufferUsages,
}

/// Validated byte offsets and primitive count for one triangle geometry in a BLAS build.
#[cfg_attr(not(any(test, all(target_vendor = "apple", feature = "metal-backend"))), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ValidatedTriangleBuild {
    pub(crate) triangle_count: u32,
    pub(crate) vertex_offset: u64,
    pub(crate) vertex_stride: u64,
    pub(crate) index_offset: Option<u64>,
    pub(crate) index_format: Option<wgpu::IndexFormat>,
    pub(crate) transform_offset: Option<u64>,
}

/// Validated byte offsets and primitive count for one AABB geometry in a BLAS build.
#[cfg_attr(not(any(test, all(target_vendor = "apple", feature = "metal-backend"))), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ValidatedAabbBuild {
    pub(crate) primitive_count: u32,
    pub(crate) byte_offset: u64,
    pub(crate) stride: u64,
}

/// Inputs for validating one triangle geometry entry during `build_acceleration_structures`.
#[cfg_attr(not(any(test, all(target_vendor = "apple", feature = "metal-backend"))), allow(dead_code))]
#[derive(Clone, Copy, Debug)]
pub(crate) struct TriangleBuildCheck<'a> {
    pub(crate) blas_flags: wgpu::AccelerationStructureFlags,
    pub(crate) created: &'a wgpu::BlasTriangleGeometrySizeDescriptor,
    pub(crate) build: &'a wgpu::BlasTriangleGeometrySizeDescriptor,
    pub(crate) vertex_buf: BufferInfo,
    pub(crate) first_vertex: u32,
    pub(crate) vertex_stride: u64,
    pub(crate) index_buf: Option<BufferInfo>,
    pub(crate) first_index: Option<u32>,
    pub(crate) transform_buf: Option<BufferInfo>,
    pub(crate) transform_offset: Option<u64>,
    pub(crate) geometry_index: usize,
    pub(crate) label: &'a str,
}

/// Validates one triangle geometry entry against its BLAS creation descriptor and input buffers.
#[cfg_attr(not(any(test, all(target_vendor = "apple", feature = "metal-backend"))), allow(dead_code))]
pub(crate) fn validate_triangle_geometry_build(
    check: &TriangleBuildCheck<'_>,
) -> Result<ValidatedTriangleBuild, String> {
    let (label, i) = (check.label, check.geometry_index);
    if check.created.flags != check.build.flags {
        return Err(format!(
            "{label}: geometry {i} flags {:?} do not match creation flags {:?}",
            check.build.flags, check.created.flags,
        ));
    }
    if check.created.vertex_format != check.build.vertex_format {
        return Err(format!(
            "{label}: geometry {i} vertex_format {:?} does not match creation format {:?}",
            check.build.vertex_format, check.created.vertex_format,
        ));
    }
    if check.build.vertex_count > check.created.vertex_count {
        return Err(format!(
            "{label}: geometry {i} vertex_count {} exceeds creation count {}",
            check.build.vertex_count, check.created.vertex_count,
        ));
    }
    let min_stride = check.created.vertex_format.min_acceleration_structure_vertex_stride();
    if check.vertex_stride < min_stride {
        return Err(format!(
            "{label}: geometry {i} vertex_stride {} is smaller than minimum {min_stride}",
            check.vertex_stride,
        ));
    }
    let stride_align = check.created.vertex_format.acceleration_structure_stride_alignment();
    if !check.vertex_stride.is_multiple_of(stride_align) {
        return Err(format!(
            "{label}: geometry {i} vertex_stride {} is not a multiple of alignment {stride_align}",
            check.vertex_stride,
        ));
    }
    if !check.vertex_buf.usage.contains(wgpu::BufferUsages::BLAS_INPUT) {
        return Err(format!("{label}: geometry {i} vertex buffer lacks BufferUsages::BLAS_INPUT"));
    }
    let vertex_offset = u64::from(check.first_vertex)
        .checked_mul(check.vertex_stride)
        .ok_or_else(|| format!("{label}: geometry {i} vertex offset overflow"))?;
    let vertex_end = u64::from(check.first_vertex)
        .checked_add(u64::from(check.build.vertex_count))
        .and_then(|v| v.checked_mul(check.vertex_stride))
        .ok_or_else(|| format!("{label}: geometry {i} vertex range overflow"))?;
    if vertex_end > check.vertex_buf.size {
        return Err(format!(
            "{label}: geometry {i} vertex range end {vertex_end} exceeds vertex buffer size {}",
            check.vertex_buf.size,
        ));
    }

    if check.created.index_count.is_some() != check.build.index_count.is_some()
        || check.created.index_format != check.build.index_format
    {
        return Err(format!(
            "{label}: geometry {i} index format/presence does not match BLAS creation descriptor",
        ));
    }
    let (triangle_count, index_offset, index_format) = match (check.created.index_count, check.build.index_count) {
        (Some(created_ic), Some(build_ic)) => {
            if build_ic > created_ic {
                return Err(format!(
                    "{label}: geometry {i} index_count {build_ic} exceeds creation count {created_ic}",
                ));
            }
            if !build_ic.is_multiple_of(3) {
                return Err(format!(
                    "{label}: geometry {i} index_count {build_ic} must be a multiple of 3",
                ));
            }
            let fmt = check.build.index_format.ok_or_else(|| {
                format!("{label}: geometry {i} index_count provided without index_format")
            })?;
            let ibuf = check.index_buf.ok_or_else(|| {
                format!("{label}: geometry {i} requires an index buffer")
            })?;
            let first_index = check.first_index.ok_or_else(|| {
                format!("{label}: geometry {i} index buffer provided without first_index")
            })?;
            if !ibuf.usage.contains(wgpu::BufferUsages::BLAS_INPUT) {
                return Err(format!("{label}: geometry {i} index buffer lacks BufferUsages::BLAS_INPUT"));
            }
            let stride = u64::from(fmt.byte_size());
            let ioff = u64::from(first_index)
                .checked_mul(stride)
                .ok_or_else(|| format!("{label}: geometry {i} index offset overflow"))?;
            let iend = u64::from(first_index)
                .checked_add(u64::from(build_ic))
                .and_then(|v| v.checked_mul(stride))
                .ok_or_else(|| format!("{label}: geometry {i} index range overflow"))?;
            if iend > ibuf.size {
                return Err(format!(
                    "{label}: geometry {i} index range end {iend} exceeds index buffer size {}",
                    ibuf.size,
                ));
            }
            (build_ic / 3, Some(ioff), Some(fmt))
        }
        (None, None) => {
            if check.index_buf.is_some() {
                return Err(format!(
                    "{label}: geometry {i} provided index buffer for non-indexed BLAS",
                ));
            }
            (check.build.vertex_count / 3, None, None)
        }
        _ => unreachable!("checked index_count.is_some() parity above"),
    };

    let wants_transform = check.blas_flags.contains(wgpu::AccelerationStructureFlags::USE_TRANSFORM);
    let transform_offset = match (wants_transform, check.transform_buf) {
        (true, Some(tbuf)) => {
            if !tbuf.usage.contains(wgpu::BufferUsages::BLAS_INPUT) {
                return Err(format!("{label}: geometry {i} transform buffer lacks BufferUsages::BLAS_INPUT"));
            }
            let toff = check.transform_offset.ok_or_else(|| {
                format!("{label}: geometry {i} transform buffer provided without transform_buffer_offset")
            })?;
            if !toff.is_multiple_of(wgpu::wgt::TRANSFORM_BUFFER_ALIGNMENT) {
                return Err(format!(
                    "{label}: geometry {i} transform_buffer_offset {toff} is not a multiple of {}",
                    wgpu::wgt::TRANSFORM_BUFFER_ALIGNMENT,
                ));
            }
            let tend = toff
                .checked_add(TRANSFORM_MATRIX_BYTES)
                .ok_or_else(|| format!("{label}: geometry {i} transform offset overflow"))?;
            if tend > tbuf.size {
                return Err(format!(
                    "{label}: geometry {i} transform range end {tend} exceeds transform buffer size {}",
                    tbuf.size,
                ));
            }
            Some(toff)
        }
        (true, None) => {
            return Err(format!("{label}: geometry {i} requires a transform buffer (USE_TRANSFORM)"));
        }
        (false, Some(_)) => {
            return Err(format!(
                "{label}: geometry {i} supplied a transform buffer without AccelerationStructureFlags::USE_TRANSFORM",
            ));
        }
        (false, None) => None,
    };

    Ok(ValidatedTriangleBuild {
        triangle_count,
        vertex_offset,
        vertex_stride: check.vertex_stride,
        index_offset,
        index_format,
        transform_offset,
    })
}

/// Validates one AABB geometry entry against its BLAS creation descriptor and input buffer.
#[cfg_attr(not(any(test, all(target_vendor = "apple", feature = "metal-backend"))), allow(dead_code))]
pub(crate) fn validate_aabb_geometry_build(
    created: &wgpu::BlasAABBGeometrySizeDescriptor,
    build: &wgpu::BlasAABBGeometrySizeDescriptor,
    aabb_buf: BufferInfo,
    stride: u64,
    primitive_offset: u32,
    geometry_index: usize,
    label: &str,
) -> Result<ValidatedAabbBuild, String> {
    if created.flags != build.flags {
        return Err(format!(
            "{label}: AABB geometry {geometry_index} flags {:?} do not match creation flags {:?}",
            build.flags, created.flags,
        ));
    }
    if build.primitive_count > created.primitive_count {
        return Err(format!(
            "{label}: AABB geometry {geometry_index} primitive_count {} exceeds creation count {}",
            build.primitive_count, created.primitive_count,
        ));
    }
    let byte_offset = u64::from(primitive_offset);
    if !byte_offset.is_multiple_of(AABB_ALIGNMENT) {
        return Err(format!(
            "{label}: AABB geometry {geometry_index} primitive_offset {primitive_offset} must be a multiple of {AABB_ALIGNMENT}",
        ));
    }
    if stride < wgpu::AABB_GEOMETRY_MIN_STRIDE || !stride.is_multiple_of(AABB_ALIGNMENT) {
        return Err(format!(
            "{label}: AABB geometry {geometry_index} stride {stride} must be >= {} and a multiple of {AABB_ALIGNMENT}",
            wgpu::AABB_GEOMETRY_MIN_STRIDE,
        ));
    }
    if !aabb_buf.usage.contains(wgpu::BufferUsages::BLAS_INPUT) {
        return Err(format!(
            "{label}: AABB geometry {geometry_index} buffer lacks BufferUsages::BLAS_INPUT",
        ));
    }
    let bytes = u64::from(build.primitive_count)
        .checked_mul(stride)
        .ok_or_else(|| format!("{label}: AABB geometry {geometry_index} byte size overflow"))?;
    let end = byte_offset
        .checked_add(bytes)
        .ok_or_else(|| format!("{label}: AABB geometry {geometry_index} buffer range overflow"))?;
    if end > aabb_buf.size {
        return Err(format!(
            "{label}: AABB geometry {geometry_index} range end {end} exceeds buffer size {}",
            aabb_buf.size,
        ));
    }
    Ok(ValidatedAabbBuild { primitive_count: build.primitive_count, byte_offset, stride })
}

/// Validates a single TLAS instance's `custom_data` and cumulative instance count.
#[cfg_attr(not(any(test, all(target_vendor = "apple", feature = "metal-backend"))), allow(dead_code))]
pub(crate) fn validate_tlas_instance(
    custom_data: u32,
    new_count: u32,
    max_instances: u32,
    label: &str,
) -> Result<(), String> {
    if custom_data > MAX_TLAS_CUSTOM_DATA {
        return Err(format!(
            "{label}: TLAS instance custom_data {custom_data:#x} exceeds 24-bit maximum ({MAX_TLAS_CUSTOM_DATA:#x})",
        ));
    }
    if new_count > max_instances {
        return Err(format!(
            "{label}: TLAS instance count {new_count} exceeds max_instances ({max_instances})",
        ));
    }
    Ok(())
}

/// Shape of a previously built BLAS, used to decide whether `PreferUpdate` can safely refit.
#[cfg_attr(not(all(target_vendor = "apple", feature = "metal-backend")), allow(dead_code))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum BlasGeometryShape {
    Triangles(Vec<(u32, wgpu::AccelerationStructureGeometryFlags)>),
    Aabbs(Vec<(u32, wgpu::AccelerationStructureGeometryFlags)>),
}

/// Returns `true` when a BLAS build can use Metal's `refitAccelerationStructure` instead of a full
/// rebuild: requires `ALLOW_UPDATE`, `PreferUpdate`, an existing build, and matching geometry shape.
#[cfg_attr(not(any(test, all(target_vendor = "apple", feature = "metal-backend"))), allow(dead_code))]
pub(crate) fn can_refit_blas(
    flags: wgpu::AccelerationStructureFlags,
    update_mode: wgpu::AccelerationStructureUpdateMode,
    previous: Option<&BlasGeometryShape>,
    next: &BlasGeometryShape,
) -> bool {
    flags.contains(wgpu::AccelerationStructureFlags::ALLOW_UPDATE)
        && update_mode == wgpu::AccelerationStructureUpdateMode::PreferUpdate
        && previous == Some(next)
}

/// Returns `true` when a TLAS build can use Metal's `refitAccelerationStructure` instead of a full
/// rebuild: requires `ALLOW_UPDATE`, `PreferUpdate`, an existing non-empty build, and identical
/// BLAS resource IDs per instance slot (transform/mask-only update).
#[cfg_attr(not(any(test, all(target_vendor = "apple", feature = "metal-backend"))), allow(dead_code))]
pub(crate) fn can_refit_tlas(
    flags: wgpu::AccelerationStructureFlags,
    update_mode: wgpu::AccelerationStructureUpdateMode,
    previous_blas_ids: Option<&[u64]>,
    next_blas_ids: &[u64],
) -> bool {
    flags.contains(wgpu::AccelerationStructureFlags::ALLOW_UPDATE)
        && update_mode == wgpu::AccelerationStructureUpdateMode::PreferUpdate
        && !next_blas_ids.is_empty()
        && previous_blas_ids == Some(next_blas_ids)
}

/// Rounds a scratch buffer sub-allocation size up to [`SCRATCH_BUFFER_ALIGNMENT`].
#[cfg_attr(not(any(test, all(target_vendor = "apple", feature = "metal-backend"))), allow(dead_code))]
pub(crate) fn align_scratch_size(size: u64) -> Option<u64> {
    if size == 0 {
        return Some(0);
    }
    size.checked_next_multiple_of(SCRATCH_BUFFER_ALIGNMENT)
}

/// Transposes a 3×4 row-major affine matrix (`[f32; 12]`) into Metal's 4 column vectors of 3 floats
/// (`MTLPackedFloat4x3`).
#[cfg_attr(not(any(test, all(target_vendor = "apple", feature = "metal-backend"))), allow(dead_code))]
pub(crate) const fn pack_transform_row_major_to_mtl_columns(t: [f32; 12]) -> [[f32; 3]; 4] {
    [
        [t[0], t[4], t[8]],
        [t[1], t[5], t[9]],
        [t[2], t[6], t[10]],
        [t[3], t[7], t[11]],
    ]
}

/// Serializes one TLAS instance into Metal's 72-byte
/// `MTLIndirectAccelerationStructureInstanceDescriptor` wire format (matching `wgpu-hal` 30.0.1).
#[cfg_attr(not(any(test, all(target_vendor = "apple", feature = "metal-backend"))), allow(dead_code))]
pub(crate) fn encode_indirect_instance_descriptor(
    transform: [f32; 12],
    mask: u8,
    custom_data: u32,
    blas_resource_id: u64,
) -> [u8; INDIRECT_INSTANCE_DESCRIPTOR_BYTES] {
    let mut out = [0u8; INDIRECT_INSTANCE_DESCRIPTOR_BYTES];
    let cols = pack_transform_row_major_to_mtl_columns(transform);
    for (slot, &v) in out[..48]
        .as_chunks_mut::<4>()
        .0
        .iter_mut()
        .zip(cols.as_flattened())
    {
        *slot = v.to_ne_bytes();
    }
    // options = MTLAccelerationStructureInstanceOptions::None (0u32) at offset 48..52.
    out[52..56].copy_from_slice(&u32::from(mask).to_ne_bytes());
    // intersectionFunctionTableOffset = 0u32 at offset 56..60.
    out[60..64].copy_from_slice(&custom_data.to_ne_bytes());
    out[64..72].copy_from_slice(&blas_resource_id.to_ne_bytes());
    out
}

#[cfg(test)]
#[path = "ray_query_tests.rs"]
mod tests;