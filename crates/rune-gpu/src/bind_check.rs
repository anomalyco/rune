//! Pure, cross-platform validation and slot-planning helpers for Rune's native Apple Metal
//! bind-group layouts, pipeline layouts, buffer bindings, dynamic offsets, and pass slot math.
//!
//! Enforces Metal's hardware argument-table ceilings per shader stage (`31` buffers, `16` samplers,
//! `128` textures, including `immediates_buffer`, `sizes_buffer`, and vertex-buffer slot
//! reservations at `30 - i`), WebGPU dynamic offset count/alignment/bounds rules, bind-group
//! layout compatibility, and checked `u8` slot arithmetic (preventing `--release` wraparound
//! aliasing).

#![forbid(unsafe_code)]
#![cfg_attr(not(test), allow(dead_code))]

use std::sync::Arc;

use crate::types::{
    BindGroupLayoutEntry, BindingType, BufferBindingType, BufferSize, BufferUsages, Features,
    ShaderStages,
};

/// Metal per-stage buffer argument-table ceiling (`[[buffer(0..31)]]`).
pub(crate) const MAX_STAGE_BUFFERS: u8 = 31;

/// Metal per-stage sampler argument-table ceiling (`[[sampler(0..16)]]`).
pub(crate) const MAX_STAGE_SAMPLERS: u8 = 16;

/// Metal per-stage texture argument-table ceiling (`[[texture(0..128)]]`).
pub(crate) const MAX_STAGE_TEXTURES: u8 = 128;

/// Maximum bind-group slots supported by Metal pass binding state (`PassBindings`).
pub(crate) const MAX_BIND_GROUPS: usize = 8;

/// Minimum buffer offset alignment enforced by Metal's advertised WebGPU limits (256 bytes).
pub(crate) const MIN_METAL_BUFFER_OFFSET_ALIGNMENT: u32 = 256;

/// The three shader stages tracked by Metal pipeline layouts: vertex (`0`), fragment (`1`),
/// and compute (`2`).
pub(crate) const STAGES: [ShaderStages; 3] = [
    ShaderStages::VERTEX,
    ShaderStages::FRAGMENT,
    ShaderStages::COMPUTE,
];

/// Slots of each kind a shader stage has handed out.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct StageCounts {
    pub(crate) buffers: u8,
    pub(crate) textures: u8,
    pub(crate) samplers: u8,
}

/// Hardware slot(s) assigned to a single [`BindGroupLayoutEntry`] in one shader stage.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AllocatedSlots {
    Buffer { slot: u8, mutable: bool },
    Sampler(u8),
    Texture { slot: u8, mutable: bool },
    ExternalTexture { planes: [u8; 3], params: u8 },
}

/// Metadata recorded per dynamic buffer binding in a Metal bind group (in ascending binding order)
/// for pass-time offset count, alignment, and buffer bounds validation.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct DynamicBufferCheck {
    pub(crate) base_offset: u64,
    pub(crate) bound_size: u64,
    pub(crate) min_binding_size: u64,
    pub(crate) buffer_size: u64,
    pub(crate) is_storage: bool,
}

/// Summary of a validated Metal pipeline layout's per-stage slot allocation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PlannedPipelineLayout {
    pub(crate) bases: Vec<[StageCounts; 3]>,
    pub(crate) stage_counts: [StageCounts; 3],
    pub(crate) immediates_buffer: [Option<u8>; 3],
    pub(crate) sizes_buffer: [Option<u8>; 3],
    pub(crate) required_groups: u8,
}

#[cold]
#[inline(never)]
fn invalid(args: std::fmt::Arguments<'_>) -> String {
    std::fmt::format(args)
}

/// Reserves one Metal buffer slot (`< 31`).
pub(crate) fn alloc_buffer_slot(counts: &mut StageCounts) -> Result<u8, String> {
    let slot = counts.buffers;
    let Some(next) = slot.checked_add(1).filter(|&n| n <= MAX_STAGE_BUFFERS) else {
        return Err(invalid(format_args!(
            "stage buffer binding slots exceed Metal limit ({MAX_STAGE_BUFFERS})"
        )));
    };
    counts.buffers = next;
    Ok(slot)
}

/// Reserves one Metal sampler slot (`< 16`).
pub(crate) fn alloc_sampler_slot(counts: &mut StageCounts) -> Result<u8, String> {
    let slot = counts.samplers;
    let Some(next) = slot.checked_add(1).filter(|&n| n <= MAX_STAGE_SAMPLERS) else {
        return Err(invalid(format_args!(
            "stage sampler binding slots exceed Metal limit ({MAX_STAGE_SAMPLERS})"
        )));
    };
    counts.samplers = next;
    Ok(slot)
}

/// Reserves one Metal texture slot (`< 128`).
pub(crate) fn alloc_texture_slot(counts: &mut StageCounts) -> Result<u8, String> {
    let slot = counts.textures;
    let Some(next) = slot.checked_add(1).filter(|&n| n <= MAX_STAGE_TEXTURES) else {
        return Err(invalid(format_args!(
            "stage texture binding slots exceed Metal limit ({MAX_STAGE_TEXTURES})"
        )));
    };
    counts.textures = next;
    Ok(slot)
}

/// Reserves 3 texture slots (`<= 128`) and 1 params buffer slot (`<= 31`) for an external texture.
pub(crate) fn alloc_external_texture_slots(counts: &mut StageCounts) -> Result<([u8; 3], u8), String> {
    let Some((planes, params, next_textures, next_buffers)) =
        crate::external_texture::allocate_external_texture_slots(counts.textures, counts.buffers)
    else {
        return Err(invalid(format_args!(
            "stage external texture binding slots exceed Metal limits ({MAX_STAGE_TEXTURES} textures, {MAX_STAGE_BUFFERS} buffers)"
        )));
    };
    if next_textures > MAX_STAGE_TEXTURES {
        return Err(invalid(format_args!(
            "stage external texture slots exceed Metal texture limit ({MAX_STAGE_TEXTURES})"
        )));
    }
    if next_buffers > MAX_STAGE_BUFFERS {
        return Err(invalid(format_args!(
            "stage external texture params slot exceeds Metal buffer limit ({MAX_STAGE_BUFFERS})"
        )));
    }
    counts.textures = next_textures;
    counts.buffers = next_buffers;
    Ok((planes, params))
}

/// Reserves one Metal buffer slot (`< 31`) for the runtime-sized storage `_mslBufferSizes` buffer.
pub(crate) fn alloc_sizes_buffer_slot(counts: &mut StageCounts) -> Result<u8, String> {
    let slot = counts.buffers;
    let Some(next) = slot.checked_add(1).filter(|&n| n <= MAX_STAGE_BUFFERS) else {
        return Err(invalid(format_args!(
            "stage buffer binding slots (including storage sizes buffer) exceed Metal limit ({MAX_STAGE_BUFFERS})"
        )));
    };
    counts.buffers = next;
    Ok(slot)
}

/// Allocates the Metal argument-table slot(s) for `entry` in a single shader stage, enforcing
/// Metal's hardware ceilings (`31` buffers, `16` samplers, `128` textures).
pub(crate) fn allocate_entry_slots(
    entry: &BindGroupLayoutEntry,
    counts: &mut StageCounts,
) -> Result<AllocatedSlots, String> {
    if entry.count.is_some() {
        let slot = alloc_buffer_slot(counts)?;
        return Ok(AllocatedSlots::Buffer { slot, mutable: false });
    }
    match entry.ty {
        BindingType::Buffer { ty, .. } => {
            let slot = alloc_buffer_slot(counts)?;
            let mutable = matches!(ty, BufferBindingType::Storage { read_only: false });
            Ok(AllocatedSlots::Buffer { slot, mutable })
        }
        BindingType::Sampler(_) => Ok(AllocatedSlots::Sampler(alloc_sampler_slot(counts)?)),
        BindingType::Texture { .. } => Ok(AllocatedSlots::Texture {
            slot: alloc_texture_slot(counts)?,
            mutable: false,
        }),
        BindingType::StorageTexture { access, .. } => Ok(AllocatedSlots::Texture {
            slot: alloc_texture_slot(counts)?,
            mutable: access != crate::types::StorageTextureAccess::ReadOnly,
        }),
        BindingType::ExternalTexture => {
            let (planes, params) = alloc_external_texture_slots(counts)?;
            Ok(AllocatedSlots::ExternalTexture { planes, params })
        }
    }
}

/// Validates a sorted slice of [`BindGroupLayoutEntry`] against duplicate bindings, external
/// texture rules, and Metal's per-stage hardware argument-table ceilings (including the
/// `sizes_buffer` slot required when a stage sees any storage buffer).
pub(crate) fn validate_bind_group_layout_entries(
    device_features: Features,
    sorted_entries: &[BindGroupLayoutEntry],
    label: &str,
) -> Result<(), String> {
    for pair in sorted_entries.windows(2) {
        if pair[0].binding == pair[1].binding {
            return Err(invalid(format_args!(
                "{label}: duplicate binding index {}",
                pair[0].binding
            )));
        }
    }
    let mut counts = [StageCounts::default(); 3];
    let mut storage = [false; 3];
    for entry in sorted_entries {
        crate::external_texture::validate_bind_group_layout_entry(device_features, entry, label)?;
        if entry.count.is_some()
            && matches!(entry.ty, BindingType::Texture { .. })
            && !device_features.contains(Features::TEXTURE_BINDING_ARRAY)
        {
            return Err(invalid(format_args!(
                "{label}: binding {} texture binding array requires Features::TEXTURE_BINDING_ARRAY",
                entry.binding,
            )));
        }
        let is_storage = matches!(
            entry.ty,
            BindingType::Buffer { ty: BufferBindingType::Storage { .. }, .. }
        );
        for (s, stage) in STAGES.iter().enumerate() {
            if !entry.visibility.contains(*stage) {
                continue;
            }
            storage[s] |= is_storage;
            allocate_entry_slots(entry, &mut counts[s]).map_err(|msg| format!("{label}: {msg}"))?;
        }
    }
    for s in 0..3 {
        if storage[s] {
            alloc_sizes_buffer_slot(&mut counts[s]).map_err(|msg| format!("{label}: {msg}"))?;
        }
    }
    Ok(())
}

/// Plans per-stage Metal argument-table slots for a pipeline layout's bind groups, immediates
/// buffer, and storage sizes buffer, invoking `on_slot(stage_index, group_index, binding, slots)`
/// for every visible binding.
pub(crate) fn plan_pipeline_layout_slots(
    groups: &[Option<&[BindGroupLayoutEntry]>],
    immediate_size: u32,
    max_immediate_size: u32,
    mut on_slot: impl FnMut(usize, u32, u32, AllocatedSlots),
) -> Result<PlannedPipelineLayout, String> {
    if groups.len() > MAX_BIND_GROUPS {
        return Err(invalid(format_args!(
            "pipeline layout bind group count {} exceeds maximum ({MAX_BIND_GROUPS})",
            groups.len(),
        )));
    }
    if immediate_size > max_immediate_size {
        return Err(invalid(format_args!(
            "pipeline layout immediate size {immediate_size} exceeds maximum ({max_immediate_size})",
        )));
    }
    let mut counts = [StageCounts::default(); 3];
    let mut immediates_buffer = [None; 3];
    let mut sizes_buffer = [None; 3];
    let mut storage = [false; 3];
    if immediate_size > 0 {
        for s in 0..3 {
            immediates_buffer[s] = Some(alloc_buffer_slot(&mut counts[s])?);
        }
    }
    let mut bases = Vec::with_capacity(groups.len());
    let mut required_groups = 0u8;
    for (group_idx, entries) in groups.iter().enumerate() {
        bases.push(counts);
        let Some(entries) = entries else {
            continue;
        };
        required_groups |= 1u8 << group_idx;
        for entry in *entries {
            let is_storage = matches!(
                entry.ty,
                BindingType::Buffer { ty: BufferBindingType::Storage { .. }, .. }
            );
            for (s, stage) in STAGES.iter().enumerate() {
                if !entry.visibility.contains(*stage) {
                    continue;
                }
                storage[s] |= is_storage;
                let allocated = allocate_entry_slots(entry, &mut counts[s])?;
                on_slot(s, group_idx as u32, entry.binding, allocated);
            }
        }
    }
    for s in 0..3 {
        if storage[s] {
            sizes_buffer[s] = Some(alloc_sizes_buffer_slot(&mut counts[s])?);
        }
    }
    Ok(PlannedPipelineLayout {
        bases,
        stage_counts: counts,
        immediates_buffer,
        sizes_buffer,
        required_groups,
    })
}

/// Validates that vertex buffer `vertex_buffer_index` maps to a valid Metal vertex buffer slot
/// (`30 - vertex_buffer_index`) and does not collide with vertex-stage bind-group, immediates,
/// or sizes buffers (`0..vertex_stage_buffers`).
pub(crate) fn check_vertex_buffer_slot(
    vertex_stage_buffers: u8,
    vertex_buffer_index: usize,
) -> Result<usize, String> {
    let max_buffers = usize::from(MAX_STAGE_BUFFERS);
    if vertex_buffer_index >= max_buffers {
        return Err(invalid(format_args!(
            "vertex buffer slot {vertex_buffer_index} exceeds Metal limit ({max_buffers})"
        )));
    }
    let metal_slot = max_buffers - 1 - vertex_buffer_index;
    if usize::from(vertex_stage_buffers) > metal_slot {
        return Err(invalid(format_args!(
            "vertex buffer slot {vertex_buffer_index} (Metal buffer slot {metal_slot}) collides with {vertex_stage_buffers} vertex-stage bind-group/immediates/sizes buffer slot(s)"
        )));
    }
    Ok(metal_slot)
}

/// Validates a `BindingResource::Buffer` against its layout entry during `create_bind_group`,
/// returning the resolved non-zero bound byte size.
#[allow(clippy::too_many_arguments)]
pub(crate) fn validate_buffer_binding(
    label: &str,
    binding: u32,
    ty: BufferBindingType,
    min_binding_size: Option<BufferSize>,
    usage: BufferUsages,
    offset: u64,
    size: Option<BufferSize>,
    buffer_size: u64,
    min_uniform_align: u32,
    min_storage_align: u32,
) -> Result<u64, String> {
    let (required_usage, kind_name, align) = match ty {
        BufferBindingType::Uniform => (BufferUsages::UNIFORM, "UNIFORM", min_uniform_align),
        BufferBindingType::Storage { .. } => (BufferUsages::STORAGE, "STORAGE", min_storage_align),
    };
    if !usage.contains(required_usage) {
        return Err(invalid(format_args!(
            "{label}: binding {binding} buffer is missing BufferUsages::{kind_name}"
        )));
    }
    let align = u64::from(align).max(1);
    if !offset.is_multiple_of(align) {
        return Err(invalid(format_args!(
            "{label}: binding {binding} buffer offset {offset} is not aligned to {align} bytes"
        )));
    }
    if offset >= buffer_size {
        return Err(invalid(format_args!(
            "{label}: binding {binding} buffer offset {offset} must be less than buffer size {buffer_size}"
        )));
    }
    let bound_size = match size {
        Some(s) => s.get(),
        None => buffer_size - offset,
    };
    if bound_size == 0
        || offset.checked_add(bound_size).is_none_or(|end| end > buffer_size)
    {
        return Err(invalid(format_args!(
            "{label}: binding {binding} buffer range {offset}..+{bound_size} exceeds buffer size {buffer_size}"
        )));
    }
    if let Some(min_sz) = min_binding_size
        && bound_size < min_sz.get()
    {
        return Err(invalid(format_args!(
            "{label}: binding {binding} buffer size {bound_size} is smaller than layout min_binding_size {}",
            min_sz.get(),
        )));
    }
    Ok(bound_size)
}

/// Validates dynamic offset count, device alignment, and `base_offset + dynamic_offset +
/// max(bound_size, min_binding_size, 1) <= buffer_size` before encoding any Metal buffer bind.
pub(crate) fn validate_dynamic_offsets(
    context: &str,
    expected_count: usize,
    bindings: &[DynamicBufferCheck],
    offsets: &[u32],
    min_uniform_align: u32,
    min_storage_align: u32,
) -> Result<(), String> {
    if offsets.len() != expected_count || bindings.len() != expected_count {
        return Err(invalid(format_args!(
            "{context}: bind group expects {expected_count} dynamic offsets, got {}",
            offsets.len(),
        )));
    }
    for (i, (binding, &dyn_off)) in bindings.iter().zip(offsets).enumerate() {
        let align = u64::from(if binding.is_storage {
            min_storage_align
        } else {
            min_uniform_align
        })
        .max(1);
        let dyn_u64 = u64::from(dyn_off);
        if !dyn_u64.is_multiple_of(align) {
            return Err(invalid(format_args!(
                "{context}: dynamic offset[{i}] ({dyn_off}) is not aligned to {align} bytes"
            )));
        }
        let Some(effective) = binding.base_offset.checked_add(dyn_u64) else {
            return Err(invalid(format_args!(
                "{context}: dynamic offset[{i}] ({dyn_off}) overflows base offset {}",
                binding.base_offset,
            )));
        };
        if !effective.is_multiple_of(align) {
            return Err(invalid(format_args!(
                "{context}: effective buffer offset {effective} for dynamic offset[{i}] is not aligned to {align} bytes"
            )));
        }
        let required = binding.bound_size.max(binding.min_binding_size).max(1);
        if effective.checked_add(required).is_none_or(|end| end > binding.buffer_size)
            || usize::try_from(effective).is_err()
        {
            return Err(invalid(format_args!(
                "{context}: dynamic offset[{i}] ({dyn_off}) + base {} + size {required} exceeds buffer size {}",
                binding.base_offset, binding.buffer_size,
            )));
        }
    }
    Ok(())
}

/// Computes `base_offset + dyn_off` and verifies `effective + bound_size.max(1) <= buffer_size`
/// (ensuring `effective < buffer_size` for Metal's `set*Buffer:offset:atIndex:`).
#[inline]
pub(crate) fn checked_buffer_bind_offset(
    base_offset: u64,
    dyn_off: u64,
    bound_size: u64,
    buffer_size: u64,
) -> Option<usize> {
    let effective = base_offset.checked_add(dyn_off)?;
    let end = effective.checked_add(bound_size.max(1))?;
    if end > buffer_size {
        return None;
    }
    usize::try_from(effective).ok()
}

/// Returns `true` when a bound `BindGroup`'s sorted layout entries match the active pipeline
/// layout slot (O(1) `Arc::ptr_eq` fast path with WebGPU structural equality fallback).
#[inline]
pub(crate) fn bind_group_layout_matches(
    actual: &Arc<[BindGroupLayoutEntry]>,
    expected: &Arc<[BindGroupLayoutEntry]>,
) -> bool {
    Arc::ptr_eq(actual, expected) || actual.as_ref() == expected.as_ref()
}

/// Checked `base + slot` for Metal buffer argument-table indices (`< 31`).
#[inline]
pub(crate) const fn checked_buffer_slot(base: u8, slot: u8) -> Option<usize> {
    match base.checked_add(slot) {
        Some(at) if at < MAX_STAGE_BUFFERS => Some(at as usize),
        _ => None,
    }
}

/// Checked `base + slot` for Metal texture argument-table indices (`< 128`).
#[inline]
pub(crate) const fn checked_texture_slot(base: u8, slot: u8) -> Option<usize> {
    match base.checked_add(slot) {
        Some(at) if at < MAX_STAGE_TEXTURES => Some(at as usize),
        _ => None,
    }
}

/// Checked `base + slot` for Metal sampler argument-table indices (`< 16`).
#[inline]
pub(crate) const fn checked_sampler_slot(base: u8, slot: u8) -> Option<usize> {
    match base.checked_add(slot) {
        Some(at) if at < MAX_STAGE_SAMPLERS => Some(at as usize),
        _ => None,
    }
}

#[cfg(test)]
#[path = "bind_check_tests.rs"]
mod tests;
