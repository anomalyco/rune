//! Pure, cross-platform parameter packing and validation helpers for WebGPU external textures
//! (`crate::types::Features::EXTERNAL_TEXTURE`, `texture_external`) on Rune's native Metal backend.
//!
//! Because `wgpu` forwards calls on a `custom` backend without running `wgpu-core`'s validation
//! pass, these helpers enforce `wgpu-core` 30.0.1's exact feature gates, plane-count/component
//! rules, sample-type checks, direct `TextureView` binding rules, slot arithmetic bounds, and
//! Naga's 208-byte `NagaExternalTextureParams` uniform buffer layout.

#![forbid(unsafe_code)]

#![cfg_attr(not(test), allow(dead_code))]
use core::mem::{offset_of, size_of};

/// Exact byte size of Naga's `NagaExternalTextureParams` MSL uniform struct (16-byte aligned).
pub(crate) const PARAMS_BYTES: usize = 208;

/// Number of Metal `[[texture(n)]]` slots consumed per `BindingType::ExternalTexture` binding.
const PLANE_SLOTS: u8 = 3;

/// Number of Metal `[[buffer(n)]]` slots consumed per `BindingType::ExternalTexture` binding.
const PARAM_BUFFER_SLOTS: u8 = 1;

/// Builds an error message off the validation fast path.
#[cold]
#[inline(never)]
fn invalid(args: std::fmt::Arguments<'_>) -> String {
    std::fmt::format(args)
}

/// Exact `NagaExternalTextureParams` uniform layout consumed by Naga's MSL external texture
/// lowering (`vendor/naga/src/front/type_gen.rs` and `wgpu_core::device::resource::ExternalTextureParams`).
///
/// Field offsets match MSL `constant NagaExternalTextureParams&`:
/// - `0..64`: `yuv_conversion_matrix` (`metal::float4x4`, column-major)
/// - `64..112`: `gamut_conversion_matrix` (`metal::float3x3`, 3 columns padded to 16 bytes each)
/// - `112..128`: `src_transfer_function` (`{ a, b, g, k }`)
/// - `128..144`: `dst_transfer_function` (`{ a, b, g, k }`)
/// - `144..168`: `sample_transform` (`metal::float3x2`, column-major)
/// - `168..192`: `load_transform` (`metal::float3x2`, column-major)
/// - `192..200`: `size` (`metal::uint2`, `[0, 0]` queries plane 0's dimensions)
/// - `200..204`: `num_planes` (`uint`, 1 = RGBA, 2 = NV12/P010, 3 = YU12)
/// - `204..208`: trailing padding to 16-byte struct span (`208`)
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct ExternalTextureParams {
    pub(crate) yuv_conversion_matrix: [f32; 16],
    pub(crate) gamut_conversion_matrix: [f32; 12],
    pub(crate) src_transfer_function: crate::types::ExternalTextureTransferFunction,
    pub(crate) dst_transfer_function: crate::types::ExternalTextureTransferFunction,
    pub(crate) sample_transform: [f32; 6],
    pub(crate) load_transform: [f32; 6],
    pub(crate) size: [u32; 2],
    pub(crate) num_planes: u32,
    pub(crate) _padding: [u8; 4],
}

const _: () = {
    assert!(size_of::<ExternalTextureParams>() == PARAMS_BYTES);
    assert!(offset_of!(ExternalTextureParams, yuv_conversion_matrix) == 0);
    assert!(offset_of!(ExternalTextureParams, gamut_conversion_matrix) == 64);
    assert!(offset_of!(ExternalTextureParams, src_transfer_function) == 112);
    assert!(offset_of!(ExternalTextureParams, dst_transfer_function) == 128);
    assert!(offset_of!(ExternalTextureParams, sample_transform) == 144);
    assert!(offset_of!(ExternalTextureParams, load_transform) == 168);
    assert!(offset_of!(ExternalTextureParams, size) == 192);
    assert!(offset_of!(ExternalTextureParams, num_planes) == 200);
    assert!(offset_of!(ExternalTextureParams, _padding) == 204);
};

impl ExternalTextureParams {
    /// Packs `desc` into Naga's `NagaExternalTextureParams` layout, inserting the required
    /// 4th-float padding element after each column of the 3x3 `gamut_conversion_matrix`.
    pub(crate) fn from_desc(desc: &crate::ExternalTextureDescriptor<'_>) -> Self {
        let g = desc.gamut_conversion_matrix;
        Self {
            yuv_conversion_matrix: desc.yuv_conversion_matrix,
            gamut_conversion_matrix: [
                g[0], g[1], g[2], 0.0,
                g[3], g[4], g[5], 0.0,
                g[6], g[7], g[8], 0.0,
            ],
            src_transfer_function: desc.src_transfer_function,
            dst_transfer_function: desc.dst_transfer_function,
            sample_transform: desc.sample_transform,
            load_transform: desc.load_transform,
            size: [desc.width, desc.height],
            num_planes: desc.num_planes() as u32,
            _padding: [0; 4],
        }
    }

    /// Identity single-plane parameters used when a regular `crate::types::TextureView` is bound directly
    /// to a `crate::types::BindingType::ExternalTexture` layout entry (`size: [0, 0]` tells Naga to query
    /// plane 0's dimensions). Matches `wgpu-core`'s `default_external_texture_params_buffer`.
    pub(crate) fn default_for_texture_view() -> Self {
        Self {
            yuv_conversion_matrix: [
                1.0, 0.0, 0.0, 0.0,
                0.0, 1.0, 0.0, 0.0,
                0.0, 0.0, 1.0, 0.0,
                0.0, 0.0, 0.0, 1.0,
            ],
            gamut_conversion_matrix: [
                1.0, 0.0, 0.0, 0.0,
                0.0, 1.0, 0.0, 0.0,
                0.0, 0.0, 1.0, 0.0,
            ],
            src_transfer_function: crate::types::ExternalTextureTransferFunction::default(),
            dst_transfer_function: crate::types::ExternalTextureTransferFunction::default(),
            sample_transform: [
                1.0, 0.0,
                0.0, 1.0,
                0.0, 0.0,
            ],
            load_transform: [
                1.0, 0.0,
                0.0, 1.0,
                0.0, 0.0,
            ],
            size: [0, 0],
            num_planes: 1,
            _padding: [0; 4],
        }
    }

    /// Serializes `self` into the exact 208 little-endian bytes read by Metal shaders without
    /// requiring `unsafe` transmutation.
    pub(crate) fn to_bytes(&self) -> [u8; PARAMS_BYTES] {
        let mut out = [0u8; PARAMS_BYTES];
        let mut cursor = 0usize;
        let mut write_f32s = |vals: &[f32]| {
            for &v in vals {
                out[cursor..cursor + 4].copy_from_slice(&v.to_le_bytes());
                cursor += 4;
            }
        };
        write_f32s(&self.yuv_conversion_matrix);
        write_f32s(&self.gamut_conversion_matrix);
        write_f32s(&[
            self.src_transfer_function.a,
            self.src_transfer_function.b,
            self.src_transfer_function.g,
            self.src_transfer_function.k,
        ]);
        write_f32s(&[
            self.dst_transfer_function.a,
            self.dst_transfer_function.b,
            self.dst_transfer_function.g,
            self.dst_transfer_function.k,
        ]);
        write_f32s(&self.sample_transform);
        write_f32s(&self.load_transform);
        out[cursor..cursor + 4].copy_from_slice(&self.size[0].to_le_bytes());
        cursor += 4;
        out[cursor..cursor + 4].copy_from_slice(&self.size[1].to_le_bytes());
        cursor += 4;
        out[cursor..cursor + 4].copy_from_slice(&self.num_planes.to_le_bytes());
        cursor += 4;
        out[cursor..cursor + 4].copy_from_slice(&self._padding);
        debug_assert_eq!(cursor + 4, PARAMS_BYTES);
        out
    }
}

/// Texture view metadata inspected during external-texture creation and bind-group validation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PlaneInfo {
    pub(crate) format: crate::types::TextureFormat,
    pub(crate) aspect: crate::types::TextureAspect,
    pub(crate) dimension: crate::types::TextureViewDimension,
    pub(crate) sample_count: u32,
    pub(crate) mip_level_count: u32,
    pub(crate) usage: crate::types::TextureUsages,
}

/// Ensures `crate::types::Features::EXTERNAL_TEXTURE` was enabled on the device.
pub(crate) fn require_feature(device_features: crate::types::Features, context: &str) -> Result<(), String> {
    if device_features.contains(crate::types::Features::EXTERNAL_TEXTURE) {
        Ok(())
    } else {
        Err(invalid(format_args!(
            "{context}: external textures require crate::types::Features::EXTERNAL_TEXTURE to be enabled on the device"
        )))
    }
}

/// Returns the required channel count for plane index `plane` of `format`, or `None` if `plane` is
/// out of range for `format`.
pub(crate) const fn expected_plane_components(
    format: crate::types::ExternalTextureFormat,
    plane: usize,
) -> Option<u8> {
    match format {
        crate::types::ExternalTextureFormat::Rgba => match plane {
            0 => Some(4),
            _ => None,
        },
        crate::types::ExternalTextureFormat::Nv12 => match plane {
            0 => Some(1),
            1 => Some(2),
            _ => None,
        },
        crate::types::ExternalTextureFormat::Yu12 => match plane {
            0..=2 => Some(1),
            _ => None,
        },
    }
}

/// Validates a `Device::create_external_texture` call against `wgpu-core` 30.0.1 rules.
pub(crate) fn validate_create_external_texture(
    device_features: crate::types::Features,
    desc: &crate::ExternalTextureDescriptor<'_>,
    planes: &[PlaneInfo],
    label: &str,
) -> Result<(), String> {
    require_feature(device_features, label)?;
    let expected_planes = desc.num_planes();
    if planes.len() != expected_planes {
        return Err(invalid(format_args!(
            "{label}: external texture format {:?} expects {expected_planes} plane(s), got {}",
            desc.format,
            planes.len(),
        )));
    }
    for (i, plane) in planes.iter().enumerate() {
        if plane.sample_count != 1 {
            return Err(invalid(format_args!(
                "{label}: external texture plane {i} cannot be multisampled (sample_count = {})",
                plane.sample_count,
            )));
        }
        let Some(sample_type) = plane.format.sample_type(Some(plane.aspect), Some(device_features)) else {
            return Err(invalid(format_args!(
                "{label}: external texture plane {i} format {:?} with aspect {:?} has no valid sample type",
                plane.format,
                plane.aspect,
            )));
        };
        if !matches!(sample_type, crate::types::TextureSampleType::Float { filterable: true }) {
            return Err(invalid(format_args!(
                "{label}: external texture plane {i} expects a filterable float sample type, got {:?} ({sample_type:?})",
                plane.format,
            )));
        }
        if plane.dimension != crate::types::TextureViewDimension::D2 {
            return Err(invalid(format_args!(
                "{label}: external texture plane {i} expects 2D view dimension, got {:?}",
                plane.dimension,
            )));
        }
        let Some(expected_components) = expected_plane_components(desc.format, i) else {
            return Err(invalid(format_args!(
                "{label}: external texture plane index {i} is out of range for {:?}",
                desc.format,
            )));
        };
        let provided_components = plane.format.components();
        if provided_components != expected_components {
            return Err(invalid(format_args!(
                "{label}: external texture format {:?} plane {i} expects {expected_components} component(s), got {:?} ({provided_components} component(s))",
                desc.format,
                plane.format,
            )));
        }
        if !plane.usage.contains(crate::types::TextureUsages::TEXTURE_BINDING) {
            return Err(invalid(format_args!(
                "{label}: external texture plane {i} is missing TextureUsages::TEXTURE_BINDING",
            )));
        }
    }
    Ok(())
}

/// Validates binding a plain `crate::types::TextureView` directly to a `crate::types::BindingType::ExternalTexture`
/// layout entry (WebGPU / `wgpu-core` 30.0.1 `texture_use_parameters`).
pub(crate) fn validate_texture_view_binding(
    binding: u32,
    view: PlaneInfo,
    label: &str,
) -> Result<(), String> {
    if view.dimension != crate::types::TextureViewDimension::D2 {
        return Err(invalid(format_args!(
            "{label}: binding {binding} external texture expects 2D TextureView dimension, got {:?}",
            view.dimension,
        )));
    }
    if view.mip_level_count != 1 {
        return Err(invalid(format_args!(
            "{label}: binding {binding} external texture expects TextureView with 1 mip level, got {}",
            view.mip_level_count,
        )));
    }
    if !matches!(
        view.format,
        crate::types::TextureFormat::Rgba8Unorm
            | crate::types::TextureFormat::Bgra8Unorm
            | crate::types::TextureFormat::Rgba16Float
    ) {
        return Err(invalid(format_args!(
            "{label}: binding {binding} external texture accepts Rgba8Unorm, Bgra8Unorm, or Rgba16Float TextureView, got {:?}",
            view.format,
        )));
    }
    if view.sample_count != 1 {
        return Err(invalid(format_args!(
            "{label}: binding {binding} external texture cannot bind multisampled TextureView (sample_count = {})",
            view.sample_count,
        )));
    }
    if !view.usage.contains(crate::types::TextureUsages::TEXTURE_BINDING) {
        return Err(invalid(format_args!(
            "{label}: binding {binding} TextureView is missing TextureUsages::TEXTURE_BINDING",
        )));
    }
    Ok(())
}

/// Validates a `crate::types::BindGroupLayoutEntry` whose type is `BindingType::ExternalTexture`.
pub(crate) fn validate_bind_group_layout_entry(
    device_features: crate::types::Features,
    entry: &crate::types::BindGroupLayoutEntry,
    label: &str,
) -> Result<(), String> {
    if !matches!(entry.ty, crate::types::BindingType::ExternalTexture) {
        return Ok(());
    }
    if !device_features.contains(crate::types::Features::EXTERNAL_TEXTURE) {
        require_feature(device_features, &format!("{label} (binding {})", entry.binding))?;
    }
    if entry.count.is_some() {
        return Err(invalid(format_args!(
            "{label}: binding {} binding arrays of external textures are not supported",
            entry.binding,
        )));
    }
    Ok(())
}

/// Maps `1..=3` plane views into the 3 Metal `[[texture(n)]]` slots expected by Naga's lowered MSL,
/// repeating plane 0 for unused slots (matching `wgpu-core`'s `create_external_texture_binding`).
pub(crate) const fn expand_plane_indices(plane_count: usize) -> Option<[usize; 3]> {
    match plane_count {
        1 => Some([0, 0, 0]),
        2 => Some([0, 1, 0]),
        3 => Some([0, 1, 2]),
        _ => None,
    }
}

/// Reserves 3 consecutive texture slots and 1 constant-buffer slot without `u8` overflow.
/// Returns `(plane_slots, params_slot, next_textures, next_buffers)`.
pub(crate) const fn allocate_external_texture_slots(
    textures: u8,
    buffers: u8,
) -> Option<([u8; 3], u8, u8, u8)> {
    let Some(t1) = textures.checked_add(1) else {
        return None;
    };
    let Some(t2) = textures.checked_add(2) else {
        return None;
    };
    let Some(next_textures) = textures.checked_add(PLANE_SLOTS) else {
        return None;
    };
    let Some(next_buffers) = buffers.checked_add(PARAM_BUFFER_SLOTS) else {
        return None;
    };
    Some(([textures, t1, t2], buffers, next_textures, next_buffers))
}

#[cfg(test)]
#[path = "external_texture_tests.rs"]
mod tests;
