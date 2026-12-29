//! Descriptor validation for DX12 textures and texture views.

#![forbid(unsafe_code)]

use crate::dx12::command::d3d12_plane_count;
use crate::dx12::{Dx12Error, map_texture_format, map_texture_format_typeless};
use crate::types::{
    self, TextureAspect, TextureDimension, TextureFormat, TextureUsages, TextureViewDescriptor,
};
use crate::win_com::d3d12::{
    D3D12_REQ_TEXTURE1D_U_DIMENSION, D3D12_REQ_TEXTURE2D_U_OR_V_DIMENSION,
    D3D12_REQ_TEXTURE3D_U_V_OR_W_DIMENSION,
};

#[inline]
const fn is_packed_yuv(format: TextureFormat) -> bool {
    matches!(format, TextureFormat::AYUV | TextureFormat::Y410)
}

#[inline]
fn supports_storage_view(format: TextureFormat, sample_count: u32) -> bool {
    sample_count == 1
        && !format.is_srgb()
        && !format.has_depth_aspect()
        && !format.has_stencil_aspect()
        && !format.is_compressed()
        && !format.is_multi_planar_format()
        && !is_packed_yuv(format)
}

#[inline]
fn are_view_formats_compatible(base: TextureFormat, view: TextureFormat) -> bool {
    base == view
        || (base.remove_srgb_suffix() == view.remove_srgb_suffix()
            && map_texture_format_typeless(base) != map_texture_format(base))
}

#[inline]
fn is_aspect_specific_format(
    tex_format: TextureFormat,
    aspect: TextureAspect,
    view_format: TextureFormat,
) -> bool {
    use TextureAspect as Ta;
    use TextureFormat as Tf;
    matches!(
        (tex_format, aspect, view_format),
        (Tf::Depth24PlusStencil8, Ta::DepthOnly, Tf::Depth24Plus)
            | (Tf::Depth24PlusStencil8, Ta::StencilOnly, Tf::Stencil8)
            | (Tf::Depth32FloatStencil8, Ta::DepthOnly, Tf::Depth32Float)
            | (Tf::Depth32FloatStencil8, Ta::StencilOnly, Tf::Stencil8)
            | (Tf::NV12, Ta::Plane0, Tf::R8Unorm)
            | (Tf::NV12, Ta::Plane1, Tf::Rg8Unorm)
            | (Tf::P010, Ta::Plane0, Tf::R16Unorm)
            | (Tf::P010, Ta::Plane1, Tf::Rg16Unorm)
    )
}

/// Validates a DX12 [`types::TextureDescriptor`] before allocating a `D3D12_RESOURCE_DESC`.
pub(super) fn validate_texture_desc(
    desc: &types::TextureDescriptor<types::Label<'_>, &[TextureFormat]>,
) -> Result<(), Dx12Error> {
    if desc.size.width == 0 || desc.size.height == 0 || desc.size.depth_or_array_layers == 0 {
        return Err(Dx12Error::InvalidArgument("texture dimensions must be non-zero".into()));
    }
    match desc.dimension {
        TextureDimension::D1 if desc.size.width > D3D12_REQ_TEXTURE1D_U_DIMENSION => {
            return Err(Dx12Error::InvalidArgument(format!(
                "D1 texture width {} exceeds max_texture_dimension_1d ({D3D12_REQ_TEXTURE1D_U_DIMENSION})",
                desc.size.width
            )));
        }
        TextureDimension::D2
            if desc.size.width > D3D12_REQ_TEXTURE2D_U_OR_V_DIMENSION
                || desc.size.height > D3D12_REQ_TEXTURE2D_U_OR_V_DIMENSION =>
        {
            return Err(Dx12Error::InvalidArgument(format!(
                "D2 texture {}x{} exceeds max_texture_dimension_2d ({D3D12_REQ_TEXTURE2D_U_OR_V_DIMENSION})",
                desc.size.width, desc.size.height
            )));
        }
        TextureDimension::D3
            if desc.size.width > D3D12_REQ_TEXTURE3D_U_V_OR_W_DIMENSION
                || desc.size.height > D3D12_REQ_TEXTURE3D_U_V_OR_W_DIMENSION
                || desc.size.depth_or_array_layers > D3D12_REQ_TEXTURE3D_U_V_OR_W_DIMENSION =>
        {
            return Err(Dx12Error::InvalidArgument(format!(
                "D3 texture {}x{}x{} exceeds max_texture_dimension_3d ({D3D12_REQ_TEXTURE3D_U_V_OR_W_DIMENSION})",
                desc.size.width, desc.size.height, desc.size.depth_or_array_layers
            )));
        }
        TextureDimension::D1 | TextureDimension::D2 | TextureDimension::D3 => {}
    }
    if desc.mip_level_count == 0 {
        return Err(Dx12Error::InvalidArgument("texture mip_level_count must be non-zero".into()));
    }
    let max_mips = desc.size.max_mips(desc.dimension);
    if desc.mip_level_count > max_mips {
        return Err(Dx12Error::InvalidArgument(format!(
            "texture mip_level_count {} exceeds max_mips {max_mips} for {:?} {:?}",
            desc.mip_level_count, desc.dimension, desc.size
        )));
    }
    if desc.sample_count == 0 || !desc.sample_count.is_power_of_two() {
        return Err(Dx12Error::InvalidArgument(format!(
            "texture sample_count {} must be a non-zero power of two",
            desc.sample_count
        )));
    }
    let is_depth = desc.format.has_depth_aspect() || desc.format.has_stencil_aspect();
    if desc.dimension == TextureDimension::D1 {
        if desc.size.height != 1 {
            return Err(Dx12Error::InvalidArgument("D1 texture requires height == 1".into()));
        }
        if is_depth || desc.format.is_compressed() {
            return Err(Dx12Error::InvalidArgument(format!(
                "D1 texture does not support format {:?}",
                desc.format
            )));
        }
        if desc.usage.contains(TextureUsages::RENDER_ATTACHMENT) {
            return Err(Dx12Error::InvalidArgument(
                "D1 texture does not support RENDER_ATTACHMENT".into(),
            ));
        }
    }
    if desc.dimension == TextureDimension::D3 && is_depth {
        return Err(Dx12Error::InvalidArgument(
            "D3 texture does not support depth/stencil formats".into(),
        ));
    }
    if desc.sample_count > 1 {
        if desc.dimension != TextureDimension::D2 {
            return Err(Dx12Error::InvalidArgument(
                "multisampled texture requires D2 dimension".into(),
            ));
        }
        if desc.mip_level_count != 1 {
            return Err(Dx12Error::InvalidArgument(
                "multisampled texture requires mip_level_count == 1".into(),
            ));
        }
        if desc.usage.contains(TextureUsages::STORAGE_BINDING) {
            return Err(Dx12Error::InvalidArgument(
                "multisampled texture does not support STORAGE_BINDING".into(),
            ));
        }
        if desc.format.is_compressed() || desc.format.is_multi_planar_format() {
            return Err(Dx12Error::InvalidArgument(format!(
                "multisampled texture does not support format {:?}",
                desc.format
            )));
        }
    }
    if is_packed_yuv(desc.format) {
        if desc.dimension != TextureDimension::D2 {
            return Err(Dx12Error::InvalidArgument(format!(
                "packed YCbCr texture format {:?} requires D2 dimension",
                desc.format
            )));
        }
        if desc.mip_level_count != 1 || desc.sample_count != 1 {
            return Err(Dx12Error::InvalidArgument(format!(
                "packed YCbCr texture format {:?} requires mip_level_count == 1 and sample_count == 1",
                desc.format
            )));
        }
        if desc.usage.contains(TextureUsages::RENDER_ATTACHMENT) {
            return Err(Dx12Error::InvalidArgument(format!(
                "packed YCbCr texture format {:?} does not support RENDER_ATTACHMENT",
                desc.format
            )));
        }
    }
    if desc.usage.contains(TextureUsages::RENDER_ATTACHMENT) && desc.format.is_compressed() {
        return Err(Dx12Error::InvalidArgument(format!(
            "compressed texture format {:?} does not support RENDER_ATTACHMENT",
            desc.format
        )));
    }
    if desc.usage.contains(TextureUsages::STORAGE_BINDING)
        && !supports_storage_view(desc.format, desc.sample_count)
    {
        return Err(Dx12Error::InvalidArgument(format!(
            "texture format {:?} does not support STORAGE_BINDING",
            desc.format
        )));
    }
    for &vf in desc.view_formats {
        if !are_view_formats_compatible(desc.format, vf) {
            return Err(Dx12Error::InvalidArgument(format!(
                "texture view format {vf:?} is incompatible with texture format {:?}",
                desc.format
            )));
        }
    }
    Ok(())
}

/// Validates `desc.usage`, `desc.aspect`, and `desc.format` against the owning texture and returns
/// the resolved `(format, effective_usage)` pair.
pub(super) fn validate_texture_view(
    tex_format: TextureFormat,
    tex_view_formats: &[TextureFormat],
    tex_usage: TextureUsages,
    tex_sample_count: u32,
    desc: &TextureViewDescriptor<types::Label<'_>>,
) -> Result<(TextureFormat, TextureUsages), Dx12Error> {
    let effective_usage = desc.usage.unwrap_or(tex_usage);
    if !tex_usage.contains(effective_usage) {
        return Err(Dx12Error::InvalidArgument(format!(
            "texture view usage {effective_usage:?} is not a subset of texture usage {tex_usage:?}"
        )));
    }
    let aspect_ok = match desc.aspect {
        TextureAspect::All => true,
        TextureAspect::DepthOnly => tex_format.has_depth_aspect(),
        TextureAspect::StencilOnly => tex_format.has_stencil_aspect(),
        TextureAspect::Plane0 => tex_format.is_multi_planar_format() && d3d12_plane_count(tex_format) > 0,
        TextureAspect::Plane1 => tex_format.is_multi_planar_format() && d3d12_plane_count(tex_format) > 1,
        TextureAspect::Plane2 => tex_format.is_multi_planar_format() && d3d12_plane_count(tex_format) > 2,
    };
    if !aspect_ok {
        return Err(Dx12Error::InvalidArgument(format!(
            "texture view aspect {:?} is incompatible with texture format {tex_format:?}",
            desc.aspect
        )));
    }
    let format = desc.format.unwrap_or(tex_format);
    let format_ok = format == tex_format
        || tex_view_formats.contains(&format)
        || is_aspect_specific_format(tex_format, desc.aspect, format);
    if !format_ok {
        return Err(Dx12Error::InvalidArgument(format!(
            "texture view format {format:?} is not allowed for texture format {tex_format:?}"
        )));
    }
    if effective_usage.contains(TextureUsages::STORAGE_BINDING)
        && !supports_storage_view(format, tex_sample_count)
    {
        return Err(Dx12Error::InvalidArgument(format!(
            "texture view format {format:?} does not support STORAGE_BINDING"
        )));
    }
    Ok((format, effective_usage))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{Extent3d, TextureDescriptor};

    fn base_desc<'a>(
        format: TextureFormat,
        usage: TextureUsages,
        view_formats: &'a [TextureFormat],
    ) -> TextureDescriptor<types::Label<'a>, &'a [TextureFormat]> {
        TextureDescriptor {
            label: None,
            size: Extent3d { width: 16, height: 16, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: TextureDimension::D2,
            format,
            usage,
            view_formats,
        }
    }

    #[test]
    fn rejects_invalid_texture_descriptors() {
        let mut d = base_desc(TextureFormat::Rgba8Unorm, TextureUsages::TEXTURE_BINDING, &[]);
        assert!(validate_texture_desc(&d).is_ok());

        d.mip_level_count = 0;
        assert!(validate_texture_desc(&d).is_err());
        d.mip_level_count = 6; // max_mips for 16x16 is 5
        assert!(validate_texture_desc(&d).is_err());
        d.mip_level_count = 5;
        assert!(validate_texture_desc(&d).is_ok());

        d.mip_level_count = 1;
        d.sample_count = 0;
        assert!(validate_texture_desc(&d).is_err());
        d.sample_count = 3;
        assert!(validate_texture_desc(&d).is_err());
        d.sample_count = 4;
        d.mip_level_count = 2;
        assert!(validate_texture_desc(&d).is_err());
        d.mip_level_count = 1;
        d.usage = TextureUsages::STORAGE_BINDING;
        assert!(validate_texture_desc(&d).is_err());

        let bad_vf = base_desc(
            TextureFormat::Rgba8Unorm,
            TextureUsages::TEXTURE_BINDING,
            &[TextureFormat::Depth32Float],
        );
        assert!(validate_texture_desc(&bad_vf).is_err());

        let ok_vf = base_desc(
            TextureFormat::Rgba8Unorm,
            TextureUsages::TEXTURE_BINDING | TextureUsages::STORAGE_BINDING,
            &[TextureFormat::Rgba8UnormSrgb],
        );
        assert!(validate_texture_desc(&ok_vf).is_ok());

        let srgb_storage = base_desc(TextureFormat::Rgba8UnormSrgb, TextureUsages::STORAGE_BINDING, &[]);
        assert!(validate_texture_desc(&srgb_storage).is_err());

        let mut d1 = base_desc(TextureFormat::Rgba8Unorm, TextureUsages::RENDER_ATTACHMENT, &[]);
        d1.dimension = TextureDimension::D1;
        d1.size.height = 1;
        assert!(validate_texture_desc(&d1).is_err());
    }

    #[test]
    fn validates_view_usage_format_and_aspect() {
        let usage = TextureUsages::TEXTURE_BINDING | TextureUsages::STORAGE_BINDING;
        let vfs = [TextureFormat::Rgba8UnormSrgb];

        // Restricting an sRGB view to TEXTURE_BINDING succeeds.
        let ok = validate_texture_view(
            TextureFormat::Rgba8Unorm,
            &vfs,
            usage,
            1,
            &TextureViewDescriptor {
                format: Some(TextureFormat::Rgba8UnormSrgb),
                usage: Some(TextureUsages::TEXTURE_BINDING),
                ..Default::default()
            },
        );
        assert_eq!(ok.ok(), Some((TextureFormat::Rgba8UnormSrgb, TextureUsages::TEXTURE_BINDING)));

        // Inheriting STORAGE_BINDING onto an sRGB view fails.
        assert!(validate_texture_view(
            TextureFormat::Rgba8Unorm,
            &vfs,
            usage,
            1,
            &TextureViewDescriptor {
                format: Some(TextureFormat::Rgba8UnormSrgb),
                ..Default::default()
            },
        )
        .is_err());

        // Requesting usage outside the texture's usage fails.
        assert!(validate_texture_view(
            TextureFormat::Rgba8Unorm,
            &[],
            TextureUsages::TEXTURE_BINDING,
            1,
            &TextureViewDescriptor {
                usage: Some(TextureUsages::RENDER_ATTACHMENT),
                ..Default::default()
            },
        )
        .is_err());

        // Unlisted / incompatible view format fails.
        assert!(validate_texture_view(
            TextureFormat::Rgba8Unorm,
            &[],
            TextureUsages::TEXTURE_BINDING,
            1,
            &TextureViewDescriptor {
                format: Some(TextureFormat::Depth32Float),
                ..Default::default()
            },
        )
        .is_err());

        // Incompatible aspect fails; valid depth/stencil aspect succeeds.
        assert!(validate_texture_view(
            TextureFormat::Rgba8Unorm,
            &[],
            TextureUsages::TEXTURE_BINDING,
            1,
            &TextureViewDescriptor {
                aspect: TextureAspect::DepthOnly,
                ..Default::default()
            },
        )
        .is_err());
        assert!(validate_texture_view(
            TextureFormat::Depth24PlusStencil8,
            &[],
            TextureUsages::TEXTURE_BINDING,
            1,
            &TextureViewDescriptor {
                aspect: TextureAspect::StencilOnly,
                ..Default::default()
            },
        )
        .is_ok());
    }
}
