//! Cross-platform binding-array capability limits and WebGPU/wgpu 30.0.1 validation helpers for
//! Rune's native Metal backend (`#4571`).
//!
//! Metal 3 Tier 2 argument buffers pack each `binding_array` into one read-only shared `MTLBuffer`
//! of 8-byte entries (`MTLResourceID` for textures and samplers; 64-bit `gpuAddress + offset` for
//! uniform and storage buffers) occupying a single stage buffer slot (`[[buffer(N)]]`).

#![forbid(unsafe_code)]

use std::num::NonZeroU32;

use crate::features::MetalCapabilities;

/// Builds an error message off the validation fast path.
#[cold]
#[inline(never)]
fn invalid(args: std::fmt::Arguments<'_>) -> String {
    std::fmt::format(args)
}

/// Minimum MSL `(major, minor)` version required to offer `TEXTURE_BINDING_ARRAY`, non-uniform
/// indexing, `PARTIALLY_BOUND_BINDING_ARRAY`, and `STORAGE_RESOURCE_BINDING_ARRAY` (Metal 3
/// `gpuResourceID` argument-buffer ABI, matching `wgpu-hal` 30.0.1).
pub(crate) const TEXTURE_BINDING_ARRAY_MIN_MSL: (u8, u8) = (3, 0);

/// Minimum MSL `(major, minor)` version required to offer `BUFFER_BINDING_ARRAY` on Tier 2
/// argument-buffer devices (matching `wgpu-hal` 30.0.1).
pub(crate) const BUFFER_BINDING_ARRAY_MIN_MSL: (u8, u8) = (2, 0);

/// Byte size of one element in a Metal Tier 2 binding-array argument buffer (`MTLResourceID` or
/// `MTLGPUAddress`, both 64 bits).
pub(crate) const ARGUMENT_ENTRY_BYTES: usize = 8;

/// All binding-array `wgpu::Features` advertised by Rune's native Metal backend when hardware
/// supports them (`UNIFORM_BUFFER_BINDING_ARRAYS` and `ACCELERATION_STRUCTURE_BINDING_ARRAY` stay
/// unadvertised to match `wgpu-hal` 30.0.1).
pub(crate) const METAL_BINDING_ARRAY_FEATURES: wgpu::Features = wgpu::Features::TEXTURE_BINDING_ARRAY
    .union(wgpu::Features::BUFFER_BINDING_ARRAY)
    .union(wgpu::Features::STORAGE_RESOURCE_BINDING_ARRAY)
    .union(wgpu::Features::SAMPLED_TEXTURE_AND_STORAGE_BUFFER_ARRAY_NON_UNIFORM_INDEXING)
    .union(wgpu::Features::STORAGE_TEXTURE_ARRAY_NON_UNIFORM_INDEXING)
    .union(wgpu::Features::PARTIALLY_BOUND_BINDING_ARRAY);

/// Active per-device binding-array element limits clamped to hardware capabilities.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct BindingArrayLimits {
    pub(crate) max_elements_per_shader_stage: u32,
    pub(crate) max_sampler_elements_per_shader_stage: u32,
}

/// Hardware maximum total binding-array elements per shader stage (`wgpu-hal` 30.0.1 parity).
///
/// Matches Metal Feature Set Tables: `1_000_000` with Tier 2 argument buffers, `96` on `Apple4+`
/// Tier 1, and `31` otherwise.
pub(crate) const fn max_elements_per_shader_stage(apple4: bool, caps: MetalCapabilities) -> u32 {
    if caps.argument_buffers_tier2 {
        1_000_000
    } else if apple4 {
        96
    } else {
        31
    }
}

/// Hardware maximum sampler binding-array elements per shader stage (`wgpu-hal` 30.0.1 parity).
///
/// Matches Metal Feature Set Tables: `500_000` on `Apple9+` (M3+/A17+), `1024` on `Apple7+` or
/// `Mac2`, `128` on `Apple6`, and `16` otherwise.
pub(crate) const fn max_sampler_elements_per_shader_stage(
    apple7: bool,
    caps: MetalCapabilities,
) -> u32 {
    if caps.apple9 {
        500_000
    } else if apple7 || caps.mac2 {
        1024
    } else if caps.apple6 {
        128
    } else {
        16
    }
}

/// Pure metadata snapshot of a texture view element in a `BindingResource::TextureViewArray`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct TextureArrayElemInfo {
    pub(crate) format: wgpu::TextureFormat,
    pub(crate) aspect: wgpu::TextureAspect,
    pub(crate) dimension: wgpu::TextureViewDimension,
    pub(crate) sample_count: u32,
    pub(crate) usage: wgpu::TextureUsages,
}

/// Returns the `wgpu::Features` required for a `BindGroupLayoutEntry` with `count: Some(_)`, or a
/// validation error when `ty` cannot form a binding array on Rune's Metal backend.
pub(crate) fn required_features_for_entry(
    ty: &wgpu::BindingType,
    binding: u32,
    label: &str,
) -> Result<wgpu::Features, String> {
    match *ty {
        wgpu::BindingType::Texture { .. } | wgpu::BindingType::Sampler(_) => {
            Ok(wgpu::Features::TEXTURE_BINDING_ARRAY)
        }
        wgpu::BindingType::StorageTexture { .. } => {
            Ok(wgpu::Features::TEXTURE_BINDING_ARRAY
                | wgpu::Features::STORAGE_RESOURCE_BINDING_ARRAY)
        }
        wgpu::BindingType::Buffer {
            has_dynamic_offset: true,
            ..
        } => Err(invalid(format_args!(
            "{label}: binding {binding} binding arrays of buffers do not support dynamic offsets"
        ))),
        wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Uniform,
            has_dynamic_offset: false,
            ..
        } => Ok(wgpu::Features::BUFFER_BINDING_ARRAY),
        wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Storage { .. },
            has_dynamic_offset: false,
            ..
        } => Ok(
            wgpu::Features::BUFFER_BINDING_ARRAY | wgpu::Features::STORAGE_RESOURCE_BINDING_ARRAY,
        ),
        wgpu::BindingType::ExternalTexture => Err(invalid(format_args!(
            "{label}: binding {binding} binding arrays of external textures are not supported"
        ))),
        wgpu::BindingType::AccelerationStructure { .. } => Err(invalid(format_args!(
            "{label}: binding {binding} binding arrays of acceleration structures are not supported"
        ))),
    }
}

#[derive(Clone, Copy, Default)]
struct StageArrayCounts {
    elements: [u64; 3],
    samplers: [u64; 3],
}

const STAGE_BITS: [(wgpu::ShaderStages, &str); 3] = [
    (wgpu::ShaderStages::VERTEX, "vertex"),
    (wgpu::ShaderStages::FRAGMENT, "fragment"),
    (wgpu::ShaderStages::COMPUTE, "compute"),
];

impl StageArrayCounts {
    fn add_entry(&mut self, entry: &wgpu::BindGroupLayoutEntry) {
        let Some(count) = entry.count else { return };
        let count = u64::from(count.get());
        let is_sampler = matches!(entry.ty, wgpu::BindingType::Sampler(_));
        for (i, &(bit, _)) in STAGE_BITS.iter().enumerate() {
            if entry.visibility.contains(bit) {
                self.elements[i] = self.elements[i].saturating_add(count);
                if is_sampler {
                    self.samplers[i] = self.samplers[i].saturating_add(count);
                }
            }
        }
    }

    fn validate(&self, limits: BindingArrayLimits, label: &str) -> Result<(), String> {
        let max_el = u64::from(limits.max_elements_per_shader_stage);
        let max_samp = u64::from(limits.max_sampler_elements_per_shader_stage);
        for (i, &(_, stage_name)) in STAGE_BITS.iter().enumerate() {
            if self.elements[i] > max_el {
                return Err(invalid(format_args!(
                    "{label}: {stage_name} stage binding array elements ({}) exceed max_binding_array_elements_per_shader_stage ({max_el})",
                    self.elements[i],
                )));
            }
            if self.samplers[i] > max_samp {
                return Err(invalid(format_args!(
                    "{label}: {stage_name} stage sampler binding array elements ({}) exceed max_binding_array_sampler_elements_per_shader_stage ({max_samp})",
                    self.samplers[i],
                )));
            }
        }
        Ok(())
    }
}

/// Validates sorted `entries` for a single `BindGroupLayout`: rejects duplicate bindings, enforces
/// required features and buffer/storage-texture rules on every `count: Some(_)` entry, and checks
/// per-stage `max_binding_array_elements_per_shader_stage` /
/// `max_binding_array_sampler_elements_per_shader_stage` limits (`wgpu-core` 30.0.1 parity).
pub(crate) fn validate_layout_entries(
    sorted_entries: &[wgpu::BindGroupLayoutEntry],
    device_features: wgpu::Features,
    limits: BindingArrayLimits,
    label: &str,
) -> Result<(), String> {
    for pair in sorted_entries.windows(2) {
        if pair[0].binding == pair[1].binding {
            return Err(invalid(format_args!(
                "{label}: duplicate bind group layout entry for binding {}",
                pair[0].binding,
            )));
        }
    }
    let mut counts = StageArrayCounts::default();
    for entry in sorted_entries {
        if let Some(count) = entry.count {
            let required = required_features_for_entry(&entry.ty, entry.binding, label)?;
            let missing = required - device_features;
            if !missing.is_empty() {
                return Err(invalid(format_args!(
                    "{label}: binding {} with count {} requires {missing:?}, which is not enabled on this Metal device",
                    entry.binding,
                    count.get(),
                )));
            }
            if let wgpu::BindingType::StorageTexture { view_dimension, .. } = entry.ty
                && matches!(
                    view_dimension,
                    wgpu::TextureViewDimension::Cube | wgpu::TextureViewDimension::CubeArray
                )
            {
                return Err(invalid(format_args!(
                    "{label}: binding {} storage texture binding array cannot use {view_dimension:?} view dimension",
                    entry.binding,
                )));
            }
            if argument_buffer_byte_len(count.get() as usize).is_none() {
                return Err(invalid(format_args!(
                    "{label}: binding {} count {} overflows argument buffer byte length",
                    entry.binding,
                    count.get(),
                )));
            }
            counts.add_entry(entry);
        }
    }
    counts.validate(limits, label)
}

/// Validates cumulative per-stage binding-array element counts across all bind groups in a
/// `PipelineLayout` (`wgpu-core` 30.0.1 parity).
pub(crate) fn validate_pipeline_layout_entries<'a>(
    groups: impl IntoIterator<Item = &'a [wgpu::BindGroupLayoutEntry]>,
    limits: BindingArrayLimits,
    label: &str,
) -> Result<(), String> {
    let mut counts = StageArrayCounts::default();
    for entries in groups {
        for entry in entries {
            counts.add_entry(entry);
        }
    }
    counts.validate(limits, label)
}

/// Validates the element count `actual` of a `BindingResource::{TextureView,Sampler,Buffer}Array`
/// against `layout_count` and `PARTIALLY_BOUND_BINDING_ARRAY` (`wgpu-core` 30.0.1
/// `check_array_binding` parity).
pub(crate) fn validate_array_binding_len(
    device_features: wgpu::Features,
    layout_count: Option<NonZeroU32>,
    actual: usize,
    binding: u32,
    label: &str,
) -> Result<(), String> {
    let Some(expected) = layout_count else {
        return Err(invalid(format_args!(
            "{label}: binding {binding} expects a single resource (count is None), got a binding array of length {actual}",
        )));
    };
    let expected = expected.get() as usize;
    if actual > expected {
        return Err(invalid(format_args!(
            "{label}: binding {binding} array has {actual} elements, exceeding layout count {expected}",
        )));
    }
    if actual != expected
        && !device_features.contains(wgpu::Features::PARTIALLY_BOUND_BINDING_ARRAY)
    {
        return Err(invalid(format_args!(
            "{label}: binding {binding} array has {actual} elements, expected {expected} (enable PARTIALLY_BOUND_BINDING_ARRAY for partial arrays)",
        )));
    }
    if actual == 0 {
        return Err(invalid(format_args!(
            "{label}: binding {binding} array must contain at least one element",
        )));
    }
    Ok(())
}

/// Rejects a scalar `BindingResource` when the layout entry declares `count: Some(expected)`.
pub(crate) fn validate_single_binding_expected(
    layout_count: Option<NonZeroU32>,
    binding: u32,
    label: &str,
) -> Result<(), String> {
    if let Some(expected) = layout_count {
        return Err(invalid(format_args!(
            "{label}: binding {binding} expects a binding array of length {}, got a single resource",
            expected.get(),
        )));
    }
    Ok(())
}

/// Validates one texture view inside a `BindingResource::TextureViewArray`.
pub(crate) fn validate_texture_array_element(
    entry_ty: &wgpu::BindingType,
    info: TextureArrayElemInfo,
    binding: u32,
    index: usize,
    label: &str,
) -> Result<(), String> {
    match *entry_ty {
        wgpu::BindingType::Texture {
            view_dimension,
            multisampled,
            ..
        } => {
            if !info.usage.contains(wgpu::TextureUsages::TEXTURE_BINDING) {
                return Err(invalid(format_args!(
                    "{label}: binding {binding}[{index}] texture lacks TEXTURE_BINDING usage",
                )));
            }
            if info.format.is_combined_depth_stencil_format()
                && info.aspect == wgpu::TextureAspect::All
            {
                return Err(invalid(format_args!(
                    "{label}: binding {binding}[{index}] combined depth-stencil view must select DepthOnly or StencilOnly aspect",
                )));
            }
            if info.dimension != view_dimension {
                return Err(invalid(format_args!(
                    "{label}: binding {binding}[{index}] view dimension {:?} does not match layout {view_dimension:?}",
                    info.dimension,
                )));
            }
            if (info.sample_count > 1) != multisampled {
                return Err(invalid(format_args!(
                    "{label}: binding {binding}[{index}] sample_count {} does not match layout multisampled={multisampled}",
                    info.sample_count,
                )));
            }
            Ok(())
        }
        wgpu::BindingType::StorageTexture {
            format,
            view_dimension,
            ..
        } => {
            if !info.usage.contains(wgpu::TextureUsages::STORAGE_BINDING) {
                return Err(invalid(format_args!(
                    "{label}: binding {binding}[{index}] texture lacks STORAGE_BINDING usage",
                )));
            }
            if info.dimension != view_dimension {
                return Err(invalid(format_args!(
                    "{label}: binding {binding}[{index}] view dimension {:?} does not match layout {view_dimension:?}",
                    info.dimension,
                )));
            }
            if info.format != format {
                return Err(invalid(format_args!(
                    "{label}: binding {binding}[{index}] format {:?} does not match layout storage format {format:?}",
                    info.format,
                )));
            }
            if info.sample_count != 1 {
                return Err(invalid(format_args!(
                    "{label}: binding {binding}[{index}] storage texture cannot be multisampled (sample_count={})",
                    info.sample_count,
                )));
            }
            Ok(())
        }
        ref other => Err(invalid(format_args!(
            "{label}: binding {binding} layout type {other:?} does not accept TextureViewArray",
        ))),
    }
}

/// Validates one buffer slice inside a `BindingResource::BufferArray` and returns its effective
/// non-zero byte length.
#[allow(clippy::too_many_arguments)]
pub(crate) fn validate_buffer_array_element(
    entry_ty: &wgpu::BindingType,
    usage: wgpu::BufferUsages,
    buf_size: u64,
    offset: u64,
    req_size: Option<wgpu::BufferSize>,
    binding: u32,
    index: usize,
    label: &str,
) -> Result<u64, String> {
    let wgpu::BindingType::Buffer {
        ty,
        min_binding_size,
        ..
    } = *entry_ty
    else {
        return Err(invalid(format_args!(
            "{label}: binding {binding} layout type {entry_ty:?} does not accept BufferArray",
        )));
    };
    let required_usage = match ty {
        wgpu::BufferBindingType::Uniform => wgpu::BufferUsages::UNIFORM,
        wgpu::BufferBindingType::Storage { .. } => wgpu::BufferUsages::STORAGE,
    };
    if !usage.contains(required_usage) {
        return Err(invalid(format_args!(
            "{label}: binding {binding}[{index}] buffer lacks {required_usage:?} usage",
        )));
    }
    if offset > buf_size {
        return Err(invalid(format_args!(
            "{label}: binding {binding}[{index}] offset {offset} exceeds buffer size {buf_size}",
        )));
    }
    let effective = match req_size {
        Some(size) => {
            let Some(end) = offset.checked_add(size.get()) else {
                return Err(invalid(format_args!(
                    "{label}: binding {binding}[{index}] offset {offset} + size {} overflows u64",
                    size.get(),
                )));
            };
            if end > buf_size {
                return Err(invalid(format_args!(
                    "{label}: binding {binding}[{index}] range {offset}..{end} exceeds buffer size {buf_size}",
                )));
            }
            size.get()
        }
        None => buf_size - offset,
    };
    if effective == 0 {
        return Err(invalid(format_args!(
            "{label}: binding {binding}[{index}] buffer binding size must be non-zero",
        )));
    }
    if let Some(min) = min_binding_size
        && effective < min.get()
    {
        return Err(invalid(format_args!(
            "{label}: binding {binding}[{index}] buffer binding size {effective} is smaller than min_binding_size {}",
            min.get(),
        )));
    }
    Ok(effective)
}

/// Computes the byte length (`element_count * 8`) for a Metal Tier 2 argument buffer, returning
/// `None` on overflow or zero length.
pub(crate) const fn argument_buffer_byte_len(element_count: usize) -> Option<usize> {
    if element_count == 0 {
        return None;
    }
    element_count.checked_mul(ARGUMENT_ENTRY_BYTES)
}

/// Element count emitted by Naga's MSL writer for a storage `binding_array` entry inside
/// `_mslBufferSizes` (`from_shader.max(from_layout).max(1)`).
#[cfg_attr(not(any(test, feature = "metal-wgsl-compiler")), allow(dead_code))]
pub(crate) const fn binding_array_naga_count(from_shader: u32, from_layout: u32) -> u32 {
    let max = if from_shader > from_layout {
        from_shader
    } else {
        from_layout
    };
    if max > 1 { max } else { 1 }
}

#[cfg(test)]
#[path = "binding_array_tests.rs"]
mod tests;