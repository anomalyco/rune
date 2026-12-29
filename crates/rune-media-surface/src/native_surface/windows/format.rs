//! DXGI format mapping, subresource/crop validation, and plane copy-target planning for Windows
//! D3D11/D3D12 shared textures.
//!
//! Pure data and validation logic compiled on Windows and under `#[cfg(test)]` on every host OS so
//! format mapping, range selection, crop bounds, even-dimension rules, and resource descriptor
//! validation are verified deterministically everywhere.

use crate::native_surface::{ColorInfo, Format, Transfer};

/// `DXGI_FORMAT_R16G16B16A16_FLOAT` (`10`).
pub(crate) const DXGI_FMT_R16G16B16A16_FLOAT: i32 = 10;
/// `DXGI_FORMAT_B8G8R8A8_UNORM` (`87`).
pub(crate) const DXGI_FMT_B8G8R8A8_UNORM: i32 = 87;
/// `DXGI_FORMAT_AYUV` (`100`): 8-bit 4:4:4 packed YCbCr (sampled as `R8G8B8A8_UNORM`: V, U, Y, A).
pub(crate) const DXGI_FMT_AYUV: i32 = 100;
/// `DXGI_FORMAT_Y410` (`101`): 10-bit 4:4:4 packed YCbCr (sampled as `R10G10B10A2_UNORM`: U, Y, V, A).
pub(crate) const DXGI_FMT_Y410: i32 = 101;
/// `DXGI_FORMAT_NV12` (`103`): 8-bit 4:2:0 biplanar (`R8Unorm` Y + `Rg8Unorm` CbCr).
pub(crate) const DXGI_FMT_NV12: i32 = 103;
/// `DXGI_FORMAT_P010` (`104`): 10-bit left-aligned 4:2:0 biplanar (`R16Unorm` Y + `Rg16Unorm` CbCr).
pub(crate) const DXGI_FMT_P010: i32 = 104;
/// Sentinel for CPU-only opaque formats (`Rgbx` / `Bgrx`) without a direct shared-texture mapping.
const DXGI_FMT_UNSUPPORTED: i32 = -1;

/// `D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL` (`0x2`).
pub(crate) const D3D12_RES_FLAG_ALLOW_DEPTH_STENCIL: i32 = 2;
/// `D3D12_RESOURCE_FLAG_DENY_SHADER_RESOURCE` (`0x8`).
pub(crate) const D3D12_RES_FLAG_DENY_SHADER_RESOURCE: i32 = 8;
/// `D3D12_RESOURCE_FLAG_ALLOW_CROSS_ADAPTER` (`0x10`).
pub(crate) const D3D12_RES_FLAG_ALLOW_CROSS_ADAPTER: i32 = 16;
/// `D3D12_TEXTURE_LAYOUT_UNKNOWN` (`0`).
pub(crate) const D3D12_TEX_LAYOUT_UNKNOWN: i32 = 0;

/// Maximum width or height (in pixels) accepted for a Windows shared texture frame.
pub(crate) const MAX_SHARED_DIM: u32 = 16384;

#[cfg(target_os = "windows")]
const _: () = {
    use rune_gpu::win_com::{
        D3D12_RESOURCE_FLAG_ALLOW_CROSS_ADAPTER, D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL,
        D3D12_RESOURCE_FLAG_DENY_SHADER_RESOURCE, D3D12_TEXTURE_LAYOUT_UNKNOWN, DXGI_FORMAT_AYUV,
        DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_NV12, DXGI_FORMAT_P010,
        DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_FORMAT_Y410,
    };
    assert!(DXGI_FMT_R16G16B16A16_FLOAT == DXGI_FORMAT_R16G16B16A16_FLOAT.0);
    assert!(DXGI_FMT_B8G8R8A8_UNORM == DXGI_FORMAT_B8G8R8A8_UNORM.0);
    assert!(DXGI_FMT_AYUV == DXGI_FORMAT_AYUV.0);
    assert!(DXGI_FMT_Y410 == DXGI_FORMAT_Y410.0);
    assert!(DXGI_FMT_NV12 == DXGI_FORMAT_NV12.0);
    assert!(DXGI_FMT_P010 == DXGI_FORMAT_P010.0);
    assert!(D3D12_RES_FLAG_ALLOW_DEPTH_STENCIL == D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL.0);
    assert!(D3D12_RES_FLAG_DENY_SHADER_RESOURCE == D3D12_RESOURCE_FLAG_DENY_SHADER_RESOURCE.0);
    assert!(D3D12_RES_FLAG_ALLOW_CROSS_ADAPTER == D3D12_RESOURCE_FLAG_ALLOW_CROSS_ADAPTER.0);
    assert!(D3D12_TEX_LAYOUT_UNKNOWN == D3D12_TEXTURE_LAYOUT_UNKNOWN.0);
};

/// Expected raw `DXGI_FORMAT` discriminant for a [`Format`].
pub(crate) const fn expected_dxgi_format(format: Format) -> i32 {
    match format {
        Format::Bgra => DXGI_FMT_B8G8R8A8_UNORM,
        Format::Rgbx | Format::Bgrx => DXGI_FMT_UNSUPPORTED,
        Format::Rgba16Float => DXGI_FMT_R16G16B16A16_FLOAT,
        Format::Nv12Video | Format::Nv12Full => DXGI_FMT_NV12,
        Format::P010Video | Format::P010Full => DXGI_FMT_P010,
        Format::AyuvVideo | Format::AyuvFull => DXGI_FMT_AYUV,
        Format::Y410Video | Format::Y410Full => DXGI_FMT_Y410,
    }
}

/// Human-readable short name for a [`Format`]'s DXGI format used in error diagnostics.
pub(crate) const fn dxgi_format_label(format: Format) -> &'static str {
    match format {
        Format::Bgra => "BGRA8",
        Format::Rgbx => "RGBX8",
        Format::Bgrx => "BGRX8",
        Format::Rgba16Float => "RGBA16F",
        Format::Nv12Video | Format::Nv12Full => "NV12",
        Format::P010Video | Format::P010Full => "P010",
        Format::AyuvVideo | Format::AyuvFull => "AYUV",
        Format::Y410Video | Format::Y410Full => "Y410",
    }
}

/// Maps a raw `DXGI_FORMAT` discriminant to its default Rune [`Format`] (video range for YCbCr).
pub(crate) fn format_from_dxgi(dxgi: i32) -> Result<Format, String> {
    match dxgi {
        DXGI_FMT_B8G8R8A8_UNORM => Ok(Format::Bgra),
        DXGI_FMT_R16G16B16A16_FLOAT => Ok(Format::Rgba16Float),
        DXGI_FMT_AYUV => Ok(Format::AyuvVideo),
        DXGI_FMT_Y410 => Ok(Format::Y410Video),
        DXGI_FMT_NV12 => Ok(Format::Nv12Video),
        DXGI_FMT_P010 => Ok(Format::P010Video),
        other => Err(format!(
            "unsupported DXGI format {other}; use BGRA8, RGBA16F, AYUV, Y410, NV12, or P010"
        )),
    }
}

/// Selects full-range (`true`) vs video-range (`false`) for YCbCr formats. RGB formats are
/// returned unchanged.
pub(crate) const fn with_full_range(format: Format, full_range: bool) -> Format {
    match format {
        Format::Nv12Video | Format::Nv12Full => {
            if full_range { Format::Nv12Full } else { Format::Nv12Video }
        }
        Format::P010Video | Format::P010Full => {
            if full_range { Format::P010Full } else { Format::P010Video }
        }
        Format::AyuvVideo | Format::AyuvFull => {
            if full_range { Format::AyuvFull } else { Format::AyuvVideo }
        }
        Format::Y410Video | Format::Y410Full => {
            if full_range { Format::Y410Full } else { Format::Y410Video }
        }
        other => other,
    }
}

/// Default [`ColorInfo`] for a newly imported texture of `format` when the caller has not
/// specified explicit color metadata (matches macOS CoreVideo and Linux dmabuf defaults).
pub(crate) fn default_color(format: Format) -> ColorInfo {
    match format {
        Format::Bgra | Format::Rgbx | Format::Bgrx => ColorInfo::default(),
        Format::Rgba16Float => ColorInfo { transfer: Transfer::Linear, ..ColorInfo::default() },
        Format::Nv12Video
        | Format::Nv12Full
        | Format::P010Video
        | Format::P010Full
        | Format::AyuvVideo
        | Format::AyuvFull
        | Format::Y410Video
        | Format::Y410Full => ColorInfo { transfer: Transfer::Bt709, ..ColorInfo::default() },
    }
}

/// Owned copy-target `(formats, is_biplanar)` for `format`. Single-plane formats repeat the
/// single format in both slots; biplanar formats return `[luma, chroma]`.
pub(crate) const fn copy_plane_formats(format: Format) -> ([rune_gpu::TextureFormat; 2], bool) {
    match format {
        Format::Bgra | Format::Bgrx => {
            ([rune_gpu::TextureFormat::Bgra8Unorm, rune_gpu::TextureFormat::Bgra8Unorm], false)
        }
        Format::Rgbx => {
            ([rune_gpu::TextureFormat::Rgba8Unorm, rune_gpu::TextureFormat::Rgba8Unorm], false)
        }
        Format::Rgba16Float => {
            ([rune_gpu::TextureFormat::Rgba16Float, rune_gpu::TextureFormat::Rgba16Float], false)
        }
        Format::Nv12Video | Format::Nv12Full => {
            ([rune_gpu::TextureFormat::R8Unorm, rune_gpu::TextureFormat::Rg8Unorm], true)
        }
        Format::P010Video | Format::P010Full => {
            ([rune_gpu::TextureFormat::R16Unorm, rune_gpu::TextureFormat::Rg16Unorm], true)
        }
        Format::AyuvVideo | Format::AyuvFull => {
            ([rune_gpu::TextureFormat::AYUV, rune_gpu::TextureFormat::AYUV], false)
        }
        Format::Y410Video | Format::Y410Full => {
            ([rune_gpu::TextureFormat::Y410, rune_gpu::TextureFormat::Y410], false)
        }
    }
}

/// Validates `[width, height]` bounds (`1..=16384`) and even dimensions for 4:2:0 biplanar
/// formats (`NV12` / `P010`).
pub(crate) fn validate_dimensions(size: [u32; 2], format: Format) -> Result<(), String> {
    if size.contains(&0) || size.iter().any(|v| *v > MAX_SHARED_DIM) {
        return Err("video size must be 1..16384".into());
    }
    if format.biplanar_bpc().is_some() && (!size[0].is_multiple_of(2) || !size[1].is_multiple_of(2))
    {
        return Err("NV12/P010 requires even dimensions".into());
    }
    Ok(())
}

/// Validates a Win32 raw kernel `HANDLE` pointer (rejects null and `INVALID_HANDLE_VALUE`).
pub(crate) fn is_valid_win_handle_raw(raw: *mut std::ffi::c_void) -> bool {
    !raw.is_null() && raw.addr() != (-1_isize) as usize
}

/// Validates a Win32 raw kernel `HANDLE` pointer, pixel [`Format`], and `[width, height]` before
/// taking ownership of `raw` in `OwnedHandle`.
///
/// Rejects null / `INVALID_HANDLE_VALUE`, CPU-only opaque formats (`Format::Rgbx` / `Format::Bgrx`),
/// and invalid dimensions (`1..=16384`, even for `NV12`/`P010`).
pub(crate) fn validate_nt_handle_texture(
    raw: *mut std::ffi::c_void,
    size: [u32; 2],
    format: Format,
) -> Result<(), String> {
    if !is_valid_win_handle_raw(raw) {
        return Err("invalid D3D12 shared texture handle".into());
    }
    if matches!(format, Format::Rgbx | Format::Bgrx) {
        return Err(format!(
            "shared texture format {} is only supported for CPU ByteFrame uploads",
            dxgi_format_label(format)
        ));
    }
    validate_dimensions(size, format)
}

/// Validates an opened D3D12 resource's descriptor against the caller's declared dimensions,
/// [`Format`], and `array_slice`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn validate_shared_resource_desc(
    is_texture_2d: bool,
    width: u64,
    height: u32,
    array_size: u32,
    mip_levels: u32,
    sample_count: u32,
    dxgi_format: i32,
    expected_size: [u32; 2],
    expected_format: Format,
    array_slice: u32,
    label: &str,
) -> Result<(), String> {
    let [ew, eh] = expected_size;
    let fmt_name = dxgi_format_label(expected_format);
    if matches!(expected_format, Format::Rgbx | Format::Bgrx) {
        return Err(format!(
            "shared texture {label} format {fmt_name} is only supported for CPU ByteFrame uploads"
        ));
    }
    if !is_texture_2d
        || width != u64::from(ew)
        || height != eh
        || mip_levels != 1
        || sample_count != 1
        || dxgi_format != expected_dxgi_format(expected_format)
    {
        return Err(format!("shared texture {label} isn't a {ew}x{eh} {fmt_name} texture"));
    }
    if array_size == 0 || array_slice >= array_size {
        return Err(format!(
            "shared texture {label} array slice {array_slice} out of bounds for array size {array_size}"
        ));
    }
    Ok(())
}

/// Validates a D3D11/D3D12 source texture descriptor for direct export or GPU slice copy.
pub(crate) fn validate_source_desc(
    width: u32,
    height: u32,
    mip_levels: u32,
    array_size: u32,
    sample_count: u32,
    array_slice: u32,
    require_single_mip: bool,
) -> Result<(), String> {
    if width == 0 || height == 0 || width > MAX_SHARED_DIM || height > MAX_SHARED_DIM {
        return Err("video size must be 1..16384".into());
    }
    if sample_count != 1 {
        return Err("multisampled textures are not supported for NativeSurface import".into());
    }
    if mip_levels == 0 || (require_single_mip && mip_levels != 1) {
        return Err("shared texture must have exactly 1 mip level".into());
    }
    if array_size == 0 || array_slice >= array_size {
        return Err(format!(
            "texture array slice {array_slice} out of bounds for array size {array_size}"
        ));
    }
    Ok(())
}

/// Validates a `[x, y, width, height]` crop rectangle inside `tex_size` for `format`, including
/// even origin and dimensions for 4:2:0 biplanar `NV12` / `P010` textures.
pub(crate) fn validate_crop_rect(
    tex_size: [u32; 2],
    crop: [u32; 4],
    format: Format,
) -> Result<[u32; 4], String> {
    let [x, y, w, h] = crop;
    validate_dimensions([w, h], format)?;
    if format.biplanar_bpc().is_some() && (!x.is_multiple_of(2) || !y.is_multiple_of(2)) {
        return Err("NV12/P010 crop origin must be even".into());
    }
    let right = x.checked_add(w).ok_or_else(|| "crop rectangle overflows texture width".to_string())?;
    let bottom = y.checked_add(h).ok_or_else(|| "crop rectangle overflows texture height".to_string())?;
    if right > tex_size[0] || bottom > tex_size[1] {
        return Err(format!(
            "crop rectangle [{x}, {y}, {w}, {h}] exceeds texture bounds {}x{}",
            tex_size[0], tex_size[1]
        ));
    }
    Ok(crop)
}

/// Whether `format` is eligible for opt-in D3D12 direct sampling without a pooled GPU copy.
///
/// `BGRA8`, `RGBA16F`, `NV12`, and `P010` can be direct-sampled in place. Packed 4:4:4 `AYUV` and
/// `Y410` (and CPU-only `Rgbx`/`Bgrx`) stay on the pooled copy path.
pub(crate) const fn supports_direct_sample_format(format: Format) -> bool {
    matches!(
        format,
        Format::Bgra
            | Format::Rgba16Float
            | Format::Nv12Video
            | Format::Nv12Full
            | Format::P010Video
            | Format::P010Full
    )
}

/// Whether an opened D3D12 shared resource descriptor is safe to sample directly in place instead
/// of copying into a pooled `CopyRing` slot.
///
/// Fails closed to `false` (copy fallback) for non-2D resources, multi-slice texture arrays,
/// non-zero array slices, mipmapped or multisampled textures, unsupported formats (including
/// `AYUV`/`Y410`), `DENY_SHADER_RESOURCE`, `ALLOW_DEPTH_STENCIL`, `ALLOW_CROSS_ADAPTER`, and
/// non-`UNKNOWN` (such as row-major cross-adapter) layouts.
#[doc(hidden)]
#[allow(clippy::too_many_arguments)]
pub const fn is_direct_sample_eligible(
    format: Format,
    is_texture_2d: bool,
    array_size: u32,
    array_slice: u32,
    mip_levels: u32,
    sample_count: u32,
    resource_flags: i32,
    texture_layout: i32,
) -> bool {
    let disallowed = D3D12_RES_FLAG_DENY_SHADER_RESOURCE
        | D3D12_RES_FLAG_ALLOW_DEPTH_STENCIL
        | D3D12_RES_FLAG_ALLOW_CROSS_ADAPTER;
    supports_direct_sample_format(format)
        && is_texture_2d
        && array_size == 1
        && array_slice == 0
        && mip_levels == 1
        && sample_count == 1
        && (resource_flags & disallowed) == 0
        && texture_layout == D3D12_TEX_LAYOUT_UNKNOWN
}

/// Validates a same-device D3D12 decoded-frame resource descriptor for direct in-place biplanar
/// sampling (`NV12` or `P010`), returning its coded `[width, height]` and default video-range
/// [`Format`].
#[allow(clippy::too_many_arguments)]
pub(crate) fn validate_d3d12_frame_desc(
    is_texture_2d: bool,
    width: u64,
    height: u32,
    array_size: u32,
    mip_levels: u32,
    sample_count: u32,
    dxgi_format: i32,
    resource_flags: i32,
    texture_layout: i32,
) -> Result<([u32; 2], Format), String> {
    if !is_texture_2d {
        return Err("D3D12 frame resource must be a 2D texture".into());
    }
    let format = match dxgi_format {
        DXGI_FMT_NV12 => Format::Nv12Video,
        DXGI_FMT_P010 => Format::P010Video,
        other => {
            return Err(format!(
                "D3D12 frame resource must be NV12 or P010 (got DXGI format {other})"
            ));
        }
    };
    let width = u32::try_from(width).map_err(|_| "video size must be 1..16384".to_string())?;
    let size = [width, height];
    validate_dimensions(size, format)?;
    if array_size != 1 {
        return Err(format!(
            "D3D12 frame resource must be a single-slice 2D texture (got array size {array_size})"
        ));
    }
    if mip_levels != 1 {
        return Err("D3D12 frame resource must have exactly 1 mip level".into());
    }
    if sample_count != 1 {
        return Err("multisampled textures are not supported for D3D12 frame import".into());
    }
    if !is_direct_sample_eligible(
        format,
        is_texture_2d,
        array_size,
        0,
        mip_levels,
        sample_count,
        resource_flags,
        texture_layout,
    ) {
        return Err(
            "D3D12 frame resource is not eligible for direct sampling (requires UNKNOWN layout \
             and must not set DENY_SHADER_RESOURCE, ALLOW_DEPTH_STENCIL, or ALLOW_CROSS_ADAPTER)"
                .into(),
        );
    }
    Ok((size, format))
}

/// Computes the D3D11 subresource index for mip level 0 of `array_slice` (`D3D11CalcSubresource`).
pub(crate) fn d3d11_mip0_subresource(array_slice: u32, mip_levels: u32) -> Result<u32, String> {
    array_slice
        .checked_mul(mip_levels)
        .ok_or_else(|| "D3D11 subresource index overflow".into())
}