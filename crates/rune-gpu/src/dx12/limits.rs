//! Direct3D 12 guaranteed hardware limits and texture extent validation.
//!
//! Direct3D 12 guarantees Feature Level 11_0+ resource dimensions on every adapter
//! (`D3D12_REQ_TEXTURE1D_U_DIMENSION = 16384`, `D3D12_REQ_TEXTURE2D_U_OR_V_DIMENSION = 16384`,
//! `D3D12_REQ_TEXTURE3D_U_V_OR_W_DIMENSION = 2048`,
//! `D3D12_REQ_TEXTURE2D_ARRAY_AXIS_DIMENSION = 2048`).

#![forbid(unsafe_code)]

use crate::types::{self, Extent3d, Limits, TextureDimension};

/// Maximum shader-visible CBV/SRV/UAV heap capacity (`65_536` descriptors, 2 MiB at 32 B/slot).
/// `Dx12Adapter::request_device` sizes each heap from `required_limits.max_non_sampler_bindings`
/// clamped to `1..=GENERAL_HEAP_CAPACITY` (so callers requesting `32_768` allocate a 1 MiB heap).
/// Note: each bind group with one or more samplers also consumes `+1` hidden SRV slot for its
/// `SamplerIndexBuffer` indirection table.
pub const GENERAL_HEAP_CAPACITY: u32 = 65_536;

/// D3D12 Feature Level 11_0+ guaranteed maximum 1D texture width
/// (`D3D12_REQ_TEXTURE1D_U_DIMENSION`).
pub const D3D12_MAX_TEXTURE_DIMENSION_1D: u32 = 16_384;

/// D3D12 Feature Level 11_0+ guaranteed maximum 2D texture width/height
/// (`D3D12_REQ_TEXTURE2D_U_OR_V_DIMENSION`).
pub const D3D12_MAX_TEXTURE_DIMENSION_2D: u32 = 16_384;

/// D3D12 Feature Level 11_0+ guaranteed maximum 3D texture extent
/// (`D3D12_REQ_TEXTURE3D_U_V_OR_W_DIMENSION`).
pub const D3D12_MAX_TEXTURE_DIMENSION_3D: u32 = 2_048;

/// D3D12 Feature Level 11_0+ guaranteed maximum 2D texture array layers
/// (`D3D12_REQ_TEXTURE2D_ARRAY_AXIS_DIMENSION`).
pub const D3D12_MAX_TEXTURE_ARRAY_LAYERS: u32 = 2_048;

/// Returns DX12 adapter-cap limits with `max_non_sampler_bindings` clamped to
/// `1..=GENERAL_HEAP_CAPACITY` (each bind group containing samplers also consumes `+1` hidden
/// `SamplerIndexBuffer` SRV slot).
#[must_use]
pub(crate) fn device_limits(requested_non_sampler_bindings: u32) -> Limits {
    Limits {
        max_texture_dimension_1d: D3D12_MAX_TEXTURE_DIMENSION_1D,
        max_texture_dimension_2d: D3D12_MAX_TEXTURE_DIMENSION_2D,
        max_texture_dimension_3d: D3D12_MAX_TEXTURE_DIMENSION_3D,
        max_texture_array_layers: D3D12_MAX_TEXTURE_ARRAY_LAYERS,
        max_non_sampler_bindings: requested_non_sampler_bindings.clamp(1, GENERAL_HEAP_CAPACITY),
        ..Limits::default()
    }
}

/// Returns the adapter limits guaranteed by every D3D12 Feature Level 11_0+ device.
#[must_use]
pub(crate) fn adapter_limits() -> Limits {
    device_limits(GENERAL_HEAP_CAPACITY)
}

/// Resolves `requested` limits for a DX12 device by clamping every field to [`adapter_limits`]
/// (never better than D3D12's guaranteed capabilities) while keeping `max_non_sampler_bindings`
/// within `1..=GENERAL_HEAP_CAPACITY` so the shader-visible CBV/SRV/UAV heap is non-empty.
#[must_use]
pub(crate) fn resolve_device_limits(requested: &Limits) -> Limits {
    let adapter = adapter_limits();
    let mut limits = requested.clone().or_worse_values_from(&adapter);
    limits.max_non_sampler_bindings =
        requested.max_non_sampler_bindings.clamp(1, GENERAL_HEAP_CAPACITY);
    limits
}

/// Validates a texture's dimensions against `limits`, returning a validation message when any
/// extent is zero or exceeds the device's limits.
pub(crate) fn validate_texture_extent(
    dimension: TextureDimension,
    size: Extent3d,
    limits: &types::Limits,
) -> Result<(), String> {
    let (w, h, d) = (size.width, size.height, size.depth_or_array_layers);
    if w == 0 || h == 0 || d == 0 {
        return Err("texture dimensions must be non-zero".into());
    }
    match dimension {
        TextureDimension::D1 => {
            if w > limits.max_texture_dimension_1d {
                return Err(format!(
                    "1D texture width {w} exceeds limit {}",
                    limits.max_texture_dimension_1d,
                ));
            }
            if h != 1 || d != 1 {
                return Err(format!(
                    "D1 texture requires height == 1 and depth_or_array_layers == 1, got {w}x{h}x{d}",
                ));
            }
        }
        TextureDimension::D2 => {
            if w > limits.max_texture_dimension_2d || h > limits.max_texture_dimension_2d {
                return Err(format!(
                    "2D texture extent {w}x{h} exceeds limit {}",
                    limits.max_texture_dimension_2d,
                ));
            }
            if d > limits.max_texture_array_layers {
                return Err(format!(
                    "2D texture array layer count {d} exceeds limit {}",
                    limits.max_texture_array_layers,
                ));
            }
        }
        TextureDimension::D3 => {
            let max_3d = limits.max_texture_dimension_3d;
            if w > max_3d || h > max_3d || d > max_3d {
                return Err(format!("3D texture extent {w}x{h}x{d} exceeds limit {max_3d}"));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "limits_tests.rs"]
mod tests;
