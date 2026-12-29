//! Validate dmabuf planes and select a Vulkan import mode from the device's modifiers.

use super::{
    DRM_FORMAT_MOD_LINEAR, DmabufFormatSpec, MAX_DMABUF_DIM, MAX_DMABUF_PLANES, SUPPORTED_FORMATS,
    VkFormatTag, checked_plane_span, format_fourcc, is_explicit_modifier, lookup_format,
};

/// One raw DRM modifier candidate reported by Vulkan before filtering.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct RawModifierCandidate {
    pub(crate) modifier: u64,
    pub(crate) plane_count: u32,
    pub(crate) has_transfer_src: bool,
    pub(crate) importable_non_disjoint: bool,
    pub(crate) importable_disjoint: bool,
    pub(crate) has_sampled_linear: bool,
    pub(crate) sampled_non_disjoint: bool,
    pub(crate) sampled_disjoint: bool,
}

/// Validated, importable explicit DRM format modifier reported by a Vulkan physical device.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ModifierProps {
    pub(crate) modifier: u64,
    pub(crate) plane_count: u32,
    pub(crate) supports_non_disjoint: bool,
    pub(crate) supports_disjoint: bool,
    pub(crate) supports_sampled_non_disjoint: bool,
    pub(crate) supports_sampled_disjoint: bool,
}

impl ModifierProps {
    /// Whether this modifier can import `spec` via either direct sampling or copy fallback.
    pub(crate) const fn is_usable_for(&self, spec: &DmabufFormatSpec) -> bool {
        let copy_ok = self.supports_non_disjoint || self.supports_disjoint;
        let sampled_ok = spec.can_any_direct_sample()
            && (self.supports_sampled_non_disjoint || self.supports_sampled_disjoint);
        copy_ok || sampled_ok
    }
}

/// Returns `true` when a Vulkan device satisfies the prerequisites to probe per-plane
/// `MUTABLE_FORMAT | EXTENDED_USAGE` direct sampling for a biplanar YCbCr (`NV12`/`P010`) format.
#[cfg_attr(not(any(target_os = "linux", test)), allow(dead_code))]
pub(crate) const fn can_probe_biplanar_direct_sample(
    has_sampler_ycbcr_conversion: bool,
    has_image_format_list: bool,
    plane0_sampled_linear: bool,
    plane1_sampled_linear: bool,
) -> bool {
    has_sampler_ycbcr_conversion
        && has_image_format_list
        && plane0_sampled_linear
        && plane1_sampled_linear
}

/// Filters and deduplicates driver-reported DRM modifiers, preserving first-seen order and
/// unconditionally stripping `DRM_FORMAT_MOD_INVALID`, out-of-range plane counts, and modifiers
/// that are not `DMA_BUF_EXT`-importable for either linear-filterable `SAMPLED` or `TRANSFER_SRC`.
pub(crate) fn filter_supported_modifiers(raw: &[RawModifierCandidate]) -> Vec<ModifierProps> {
    let mut out = Vec::with_capacity(raw.len());
    for c in raw {
        if !is_explicit_modifier(c.modifier)
            || c.plane_count == 0
            || c.plane_count as usize > MAX_DMABUF_PLANES
        {
            continue;
        }
        let supports_non_disjoint = c.has_transfer_src && c.importable_non_disjoint;
        let supports_disjoint = c.has_transfer_src && c.importable_disjoint;
        let supports_sampled_non_disjoint = c.has_sampled_linear && c.sampled_non_disjoint;
        let supports_sampled_disjoint = c.has_sampled_linear && c.sampled_disjoint;
        if !supports_non_disjoint
            && !supports_disjoint
            && !supports_sampled_non_disjoint
            && !supports_sampled_disjoint
        {
            continue;
        }
        if out.iter().any(|existing: &ModifierProps| existing.modifier == c.modifier) {
            continue;
        }
        out.push(ModifierProps {
            modifier: c.modifier,
            plane_count: c.plane_count,
            supports_non_disjoint,
            supports_disjoint,
            supports_sampled_non_disjoint,
            supports_sampled_disjoint,
        });
    }
    out
}

#[cold]
#[inline(never)]
fn dmabuf_err(args: std::fmt::Arguments<'_>) -> String {
    std::fmt::format(args)
}

/// Checks whether `device_features` enables everything required to import `spec`.
pub(crate) fn check_format_features(
    spec: &DmabufFormatSpec,
    device_features: rune_gpu::Features,
) -> Result<(), String> {
    if !device_features.contains(rune_gpu::Features::VULKAN_EXTERNAL_MEMORY_DMA_BUF) {
        return Err("this GPU device doesn't import dmabufs".into());
    }
    let required = spec.required_features();
    if !device_features.contains(required) {
        return Err(dmabuf_err(format_args!(
            "dmabuf format {} requires wgpu features {required:?} on this device",
            spec.name
        )));
    }
    Ok(())
}

/// Builds the deduplicated `(fourcc, modifier)` list returned by `import_formats()`.
pub(crate) fn build_import_formats<'a>(
    device_features: rune_gpu::Features,
    mut mods_for_vk: impl FnMut(VkFormatTag) -> &'a [ModifierProps],
) -> Vec<(u32, u64)> {
    if !device_features.contains(rune_gpu::Features::VULKAN_EXTERNAL_MEMORY_DMA_BUF) {
        return Vec::new();
    }
    let mut out = Vec::new();
    for spec in SUPPORTED_FORMATS {
        if !device_features.contains(spec.required_features()) {
            continue;
        }
        for props in mods_for_vk(spec.vk_format) {
            if is_explicit_modifier(props.modifier)
                && props.is_usable_for(spec)
                && !out.contains(&(spec.fourcc, props.modifier))
            {
                out.push((spec.fourcc, props.modifier));
            }
        }
    }
    out
}

/// Per-plane metadata extracted from `DmabufPlane` (`lseek` + `fstat`) for pure validation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PlaneMeta {
    pub(crate) offset: u32,
    pub(crate) stride: u32,
    pub(crate) modifier: u64,
    /// Return value of `lseek(fd, 0, SEEK_END)` (negative on failure).
    pub(crate) fd_len: i64,
    /// `(st_dev, st_ino)` from `fstat(fd)` when available, used to detect shared dma-buf backing.
    pub(crate) dev_ino: Option<(u64, u64)>,
}

/// Validated summary of a `DmabufBuffer`'s planes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ValidatedBuffer {
    pub(crate) spec: &'static DmabufFormatSpec,
    pub(crate) modifier: u64,
    /// `true` when `planes.len() == 1` or every plane has matching `(st_dev, st_ino)`.
    pub(crate) same_backing: bool,
    /// Approximate memory footprint in bytes (for the importer's `OPENED_BYTES` eviction budget).
    pub(crate) estimated_bytes: u64,
}

/// Validates fourcc, explicit modifier, plane count, dimensions, stride/offset overflow, and file
/// bounds for `DmabufBuffer::new` / `DmabufBuffer::from_planes`.
pub(crate) fn validate_buffer_planes(
    planes: &[PlaneMeta],
    size: [u32; 2],
    fourcc: u32,
) -> Result<ValidatedBuffer, String> {
    let spec = lookup_format(fourcc)
        .ok_or_else(|| dmabuf_err(format_args!("unsupported dmabuf format {}", format_fourcc(fourcc))))?;
    let [width, height] = size;
    if width == 0 || height == 0 || width > MAX_DMABUF_DIM || height > MAX_DMABUF_DIM {
        return Err(dmabuf_err(format_args!("dmabuf size must be 1..{MAX_DMABUF_DIM}")));
    }
    if spec.is_subsampled_420() && (!width.is_multiple_of(2) || !height.is_multiple_of(2)) {
        return Err(dmabuf_err(format_args!("dmabuf format {} requires even dimensions, got {width}x{height}", spec.name)));
    }
    if planes.is_empty() || planes.len() > MAX_DMABUF_PLANES {
        return Err(dmabuf_err(format_args!("dmabuf plane count {} must be 1..={MAX_DMABUF_PLANES}", planes.len())));
    }
    let modifier = planes[0].modifier;
    if !is_explicit_modifier(modifier) {
        return Err(dmabuf_err(format_args!(
            "dmabuf modifier {modifier:#x} (DRM_FORMAT_MOD_INVALID) is implicit and forbidden under VK_EXT_image_drm_format_modifier; pass an explicit modifier from import_formats()"
        )));
    }
    for (i, plane) in planes.iter().enumerate().skip(1) {
        if plane.modifier != modifier {
            return Err(dmabuf_err(format_args!(
                "dmabuf plane {i} modifier {:#x} doesn't match plane 0 modifier {modifier:#x}",
                plane.modifier
            )));
        }
    }
    if modifier == DRM_FORMAT_MOD_LINEAR && planes.len() != usize::from(spec.logical_planes) {
        return Err(dmabuf_err(format_args!(
            "linear dmabuf format {} requires {} plane(s), got {}",
            spec.name,
            spec.logical_planes,
            planes.len()
        )));
    }
    for (i, plane) in planes.iter().enumerate() {
        if plane.fd_len <= 0 {
            return Err(dmabuf_err(format_args!("dmabuf plane {i} has invalid length {} bytes", plane.fd_len)));
        }
        let fd_len = plane.fd_len as u64;
        if modifier == DRM_FORMAT_MOD_LINEAR {
            let (min_row, rows) = spec
                .linear_plane_requirements(size, i)
                .ok_or_else(|| dmabuf_err(format_args!("dmabuf plane {i} out of range for linear {}", spec.name)))?;
            if u64::from(plane.stride) < min_row {
                return Err(dmabuf_err(format_args!(
                    "dmabuf plane {i} rows of {} bytes can't hold {min_row} bytes for {width}x{height} {}",
                    plane.stride, spec.name
                )));
            }
            let needed = checked_plane_span(u64::from(plane.offset), u64::from(plane.stride), rows)?;
            if fd_len < needed {
                return Err(dmabuf_err(format_args!("dmabuf plane {i} of {fd_len} bytes can't hold {needed}")));
            }
        } else {
            // Non-linear explicit modifiers (tiled, CCS/DCC auxiliary, clear-color, AFBC) may
            // legitimately use small or zero stride on metadata/compressed planes. Validate offset
            // bounds and overflow here; exact hardware allocation size (`requirements.size`) is
            // checked against the fd length at Vulkan import time.
            checked_plane_span(u64::from(plane.offset), u64::from(plane.stride), 1).map(|_| ())?;
            if u64::from(plane.offset) >= fd_len {
                return Err(dmabuf_err(format_args!(
                    "dmabuf plane {i} offset {} exceeds file length {fd_len}",
                    plane.offset
                )));
            }
        }
    }
    let same_backing = planes.len() == 1
        || planes[0]
            .dev_ino
            .is_some_and(|first| planes[1..].iter().all(|p| p.dev_ino == Some(first)));
    let estimated_bytes = estimate_backing_bytes(planes);
    Ok(ValidatedBuffer { spec, modifier, same_backing, estimated_bytes })
}

fn estimate_backing_bytes(planes: &[PlaneMeta]) -> u64 {
    let mut seen = [(0u64, 0u64); MAX_DMABUF_PLANES];
    let mut seen_len = 0usize;
    let mut total = 0u64;
    for plane in planes {
        let len = u64::try_from(plane.fd_len).unwrap_or(0);
        if let Some(id) = plane.dev_ino {
            if seen[..seen_len].contains(&id) {
                continue;
            }
            seen[seen_len] = id;
            seen_len += 1;
        }
        total = total.saturating_add(len);
    }
    total
}

/// How `VkDeviceMemory` is imported and bound for a validated dmabuf image.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BindingPlan {
    /// 1 memory plane (`drmFormatModifierPlaneCount == 1`), dedicated allocation.
    SinglePlane,
    /// `2..=4` memory planes sharing one dma-buf kernel object, single dedicated allocation.
    NonDisjointMultiPlane,
    /// `2..=4` memory planes bound individually via `VK_IMAGE_CREATE_DISJOINT_BIT` +
    /// `vkBindImageMemory2` (`MEMORY_PLANE_0..3_EXT`, without `VkMemoryDedicatedAllocateInfo`).
    DisjointMultiPlane,
}

/// Selected Vulkan import mode for a validated Linux dmabuf.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ImportMode {
    /// Sample a single-plane imported `VkImage` directly in `SHADER_READ_ONLY_OPTIMAL` with zero
    /// intermediate GPU copy. Opaque `XRGB`/`XBGR` formats force alpha to `1.0` via `VkImageView`
    /// component swizzle.
    DirectSample { opaque_alpha: bool },
    /// Sample a biplanar YCbCr (`NV12`/`P010`) imported `VkImage` directly in
    /// `SHADER_READ_ONLY_OPTIMAL` via per-plane `PLANE_0`/`PLANE_1` `VkImageView`s
    /// (`MUTABLE_FORMAT | EXTENDED_USAGE` + `VkImageFormatListCreateInfo`) with zero intermediate
    /// GPU copy.
    DirectSamplePlanes,
    /// Fallback: copy from a `TRANSFER_SRC`-only imported `VkImage` into a 3-slot pooled
    /// `rune_gpu::Texture` (used for `AR30`/`XR30` R<->B swizzle, `prefer_copy(true)` when
    /// `TRANSFER_SRC` is importable, or modifiers/drivers lacking direct-sample support).
    Copy,
}

/// Combined Vulkan memory-binding and import-mode plan for a validated Linux dmabuf.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ImportPlan {
    pub(crate) binding: BindingPlan,
    pub(crate) mode: ImportMode,
}

const fn select_binding(
    plane_count: usize,
    same_backing: bool,
    supports_non_disjoint: bool,
    supports_disjoint: bool,
) -> Option<BindingPlan> {
    if plane_count == 1 {
        if supports_non_disjoint { Some(BindingPlan::SinglePlane) } else { None }
    } else if same_backing && supports_non_disjoint {
        Some(BindingPlan::NonDisjointMultiPlane)
    } else if supports_disjoint {
        Some(BindingPlan::DisjointMultiPlane)
    } else {
        None
    }
}

/// Selects the lowest-cost legal Vulkan import mode and memory-binding strategy after validating
/// device features, explicit modifier support, and exact `drmFormatModifierPlaneCount` match:
/// - By default (`prefer_copy == false`), prefers [`ImportMode::DirectSample`] (single-plane) or
///   [`ImportMode::DirectSamplePlanes`] (biplanar `NV12`/`P010`) when the modifier supports
///   linear-filterable `SAMPLED_IMAGE` importability for the buffer's backing layout, and falls
///   back to [`ImportMode::Copy`] when `TRANSFER_SRC` is importable.
/// - When `prefer_copy == true`, prefers [`ImportMode::Copy`] when `TRANSFER_SRC` is importable,
///   and falls back to direct sampling on `SAMPLED`-only modifiers instead of failing.
pub(crate) fn plan_import(
    spec: &DmabufFormatSpec,
    modifier: u64,
    plane_count: usize,
    same_backing: bool,
    supported_modifiers: &[ModifierProps],
    device_features: rune_gpu::Features,
    prefer_copy: bool,
) -> Result<ImportPlan, String> {
    check_format_features(spec, device_features)?;
    if !is_explicit_modifier(modifier) {
        return Err(dmabuf_err(format_args!(
            "dmabuf modifier {modifier:#x} (DRM_FORMAT_MOD_INVALID) is implicit and forbidden under VK_EXT_image_drm_format_modifier"
        )));
    }
    let props = supported_modifiers
        .iter()
        .find(|p| p.modifier == modifier)
        .ok_or_else(|| {
            dmabuf_err(format_args!(
                "dmabuf modifier {modifier:#x} isn't supported for {} ({}) on this GPU device",
                spec.name,
                format_fourcc(spec.fourcc)
            ))
        })?;
    if plane_count != props.plane_count as usize {
        return Err(dmabuf_err(format_args!(
            "dmabuf format {} with modifier {modifier:#x} expects {} plane(s), got {plane_count}",
            spec.name, props.plane_count
        )));
    }
    let direct_mode = if spec.can_direct_sample() {
        Some(ImportMode::DirectSample { opaque_alpha: spec.opaque_alpha })
    } else if spec.can_direct_sample_planes() {
        Some(ImportMode::DirectSamplePlanes)
    } else {
        None
    };
    let direct_plan = direct_mode.and_then(|mode| {
        select_binding(
            plane_count,
            same_backing,
            props.supports_sampled_non_disjoint,
            props.supports_sampled_disjoint,
        )
        .map(|binding| ImportPlan { binding, mode })
    });
    let copy_plan = select_binding(
        plane_count,
        same_backing,
        props.supports_non_disjoint,
        props.supports_disjoint,
    )
    .map(|binding| ImportPlan { binding, mode: ImportMode::Copy });
    if let Some(plan) = if prefer_copy { copy_plan.or(direct_plan) } else { direct_plan.or(copy_plan) } {
        return Ok(plan);
    }
    if plane_count == 1 {
        Err(dmabuf_err(format_args!(
            "dmabuf format {} with modifier {modifier:#x} isn't importable as a single plane",
            spec.name
        )))
    } else {
        Err(dmabuf_err(format_args!(
            "dmabuf format {} with modifier {modifier:#x} requires a shared backing fd (device doesn't support VK_IMAGE_CREATE_DISJOINT_BIT for this modifier)",
            spec.name
        )))
    }
}

/// Selects the Vulkan memory-binding strategy for a validated dmabuf.
#[cfg(test)]
pub(crate) fn plan_import_binding(
    spec: &DmabufFormatSpec,
    modifier: u64,
    plane_count: usize,
    same_backing: bool,
    supported_modifiers: &[ModifierProps],
    device_features: rune_gpu::Features,
) -> Result<BindingPlan, String> {
    plan_import(
        spec,
        modifier,
        plane_count,
        same_backing,
        supported_modifiers,
        device_features,
        false,
    )
    .map(|plan| plan.binding)
}

/// `VkImageAspectFlags` emitted in external acquire/release `VkImageMemoryBarrier`s.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BarrierAspects {
    /// Single barrier with `VK_IMAGE_ASPECT_COLOR_BIT` (all non-disjoint images and all
    /// single-logical-plane formats including multi-memory-plane CCS/DCC modifiers).
    Color,
    /// Separate barriers for `VK_IMAGE_ASPECT_PLANE_0_BIT` and `PLANE_1_BIT` (disjoint biplanar
    /// YCbCr formats `NV12` and `P010`).
    Biplanar,
}

/// Chooses spec-compliant `VkImageMemoryBarrier` aspect mask(s) for `spec` and `binding`.
pub(crate) const fn barrier_aspects(spec: &DmabufFormatSpec, binding: BindingPlan) -> BarrierAspects {
    if spec.logical_planes == 2 && matches!(binding, BindingPlan::DisjointMultiPlane) {
        BarrierAspects::Biplanar
    } else {
        BarrierAspects::Color
    }
}
