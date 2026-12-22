//! Shared RGBA8 head mip-range selection and lazy mip-0 capping for `ImageUploadWorker`.

use rune_image::GpuUploadPayload;

use crate::upload::head_control::max_mip_level_count;

/// Validated RGBA8 head upload slice derived from a [`GpuUploadPayload`] and `max_dim`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in super::super) enum RgbaHeadRange {
    Invalid,
    TailOnly,
    Ready {
        base_mip: usize,
        base_mip_u32: u32,
        base_dims: (u32, u32),
        gpu_mips: u32,
    },
}

/// Computes the RGBA8 head mip slice for `payload`.
///
/// Default (`with_gpu_only(false)`) payloads upload only `base_mip` (`gpu_mips = 1`) so standalone
/// textures drawn `>= 0.5×` never allocate or upload unused sub-mips (or trigger lazy CPU
/// `build_sub_mips`); downscaled draws expand on the GPU via `MipmapGenerator`.
/// `with_gpu_only(true)` payloads keep all `effective_mips - base_mip` head levels because their
/// CPU pixels are released immediately on publish.
pub(in super::super) fn rgba_head_range(
    payload: &GpuUploadPayload,
    budgeted: bool,
    max_dim: u32,
) -> RgbaHeadRange {
    let total_mips = payload.mip_count();
    let base_size = payload.size();
    if total_mips == 0
        || base_size[0] == 0
        || base_size[1] == 0
        || total_mips > max_mip_level_count(base_size[0], base_size[1]) as usize
    {
        return RgbaHeadRange::Invalid;
    }
    let effective_mips = if budgeted {
        rune_image::head_mip_count(base_size, total_mips)
    } else {
        total_mips
    };
    if effective_mips == 0 {
        return RgbaHeadRange::TailOnly;
    }
    let mut base_mip = 0usize;
    let mut base_dims = (0u32, 0u32);
    while base_mip < effective_mips {
        if let Some((w, h, _)) = payload.rgba_mip(base_mip)
            && w > 0
            && h > 0
            && w.max(h) <= max_dim
        {
            base_dims = (w, h);
            break;
        }
        base_mip += 1;
    }
    if base_dims.0 == 0 || base_dims.1 == 0 {
        return RgbaHeadRange::Invalid;
    }
    let (Some(remaining), Some(base_mip_u32)) =
        (u32::try_from(effective_mips - base_mip).ok(), u32::try_from(base_mip).ok())
    else {
        return RgbaHeadRange::Invalid;
    };
    let gpu_mips = if rune_image::place::is_gpu_only_payload(payload.source_id, payload.generation)
    {
        remaining
    } else {
        1
    };
    RgbaHeadRange::Ready { base_mip, base_mip_u32, base_dims, gpu_mips }
}
