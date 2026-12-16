//! Pure validation and execution-plan selection for `CommandEncoder::clear_texture` on Rune's
//! native Apple Metal backend.
//!
//! Kept free of Objective-C types so every aspect check, mip/layer bounds check, clear-mode
//! choice, and zero-buffer strip calculation runs deterministically on Linux, Windows, and macOS.

use std::fmt;
use std::ops::Range;

use crate::types::{Extent3d, ImageSubresourceRange, TextureAspect, TextureDimension, TextureFormat};

/// Texture metadata inspected when validating and planning a `CommandEncoder::clear_texture` call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ClearTarget {
    pub(crate) format: TextureFormat,
    pub(crate) dimension: TextureDimension,
    /// Mip-0 extent (`depth_or_array_layers` is depth for 3D textures, else array layer count).
    pub(crate) size: Extent3d,
    pub(crate) mips: u32,
    pub(crate) sample_count: u32,
    /// Whether the underlying `MTLTexture` includes `MTLTextureUsage::RenderTarget`.
    pub(crate) has_render_target: bool,
}

impl ClearTarget {
    /// Logical array-layer count of this texture (`1` for `3D` textures, where
    /// `depth_or_array_layers` is depth rather than array layers).
    pub(crate) const fn array_layers(self) -> u32 {
        match self.dimension {
            TextureDimension::D3 => 1,
            TextureDimension::D1 | TextureDimension::D2 => self.size.depth_or_array_layers,
        }
    }
}

/// Resolved texture aspect(s) to clear to zero.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ClearAspect {
    Color,
    Depth,
    Stencil,
    DepthStencil,
}

impl ClearAspect {
    /// All aspects present on `format`, used by lazy/eager full-subresource zero clears.
    pub(crate) fn for_format_all(format: TextureFormat) -> Self {
        if format.is_depth_stencil_format() {
            match (format.has_depth_aspect(), format.has_stencil_aspect()) {
                (true, true) => Self::DepthStencil,
                (true, false) => Self::Depth,
                (false, true) => Self::Stencil,
                (false, false) => Self::Color,
            }
        } else {
            Self::Color
        }
    }

    pub(crate) const fn includes_depth(self) -> bool {
        matches!(self, Self::Depth | Self::DepthStencil)
    }

    pub(crate) const fn includes_stencil(self) -> bool {
        matches!(self, Self::Stencil | Self::DepthStencil)
    }
}

/// GPU mechanism selected to zero the validated subresource range.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ClearMode {
    /// Clear-only `MTLRenderPassDescriptor` per `(mip, layer)` (`MTLLoadAction::Clear`,
    /// `MTLStoreAction::Store`). Handles single-sample and multisampled 2D, 2D-array, cube, and
    /// cube-array color, depth, stencil, and combined depth-stencil textures.
    RenderPass,
    /// Blit zero-filled buffer strips via `MTLBlitCommandEncoder::copyFromBuffer:...toTexture:...`.
    /// Handles 1D, 3D, non-renderable color (e.g. `Rgb9e5Ufloat` or textures lacking
    /// `RENDER_ATTACHMENT`), and compressed (BC, ETC2/EAC, ASTC) single-sample textures.
    BufferCopy {
        block_bytes: u32,
        block_width: u32,
        block_height: u32,
    },
}

/// Validated, non-empty `CommandEncoder::clear_texture` plan.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ClearPlan {
    pub(crate) aspect: ClearAspect,
    pub(crate) mode: ClearMode,
    pub(crate) mips: Range<u32>,
    pub(crate) layers: Range<u32>,
}

/// Row stride and strip height for zero-buffer blit copies of a single mip level.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct BufferCopyLayout {
    /// Aligned bytes per block row (`<= zeros_len`, a multiple of `max(4, block_bytes)`).
    pub(crate) bytes_per_row: usize,
    /// Number of virtual texel rows copied per blit strip (always a nonzero multiple of
    /// `block_height`, so tail rows can be clamped to `mip_height - y`).
    pub(crate) strip_rows: usize,
}

/// Why `CommandEncoder::clear_texture` was rejected as a validation error.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ClearTextureError {
    MissingAspect {
        format: TextureFormat,
        aspect: TextureAspect,
    },
    InvalidMipRange {
        mips: u32,
        base: u32,
        count: Option<u32>,
    },
    InvalidLayerRange {
        layers: u32,
        base: u32,
        count: Option<u32>,
    },
    NoValidClearMode {
        format: TextureFormat,
        dimension: TextureDimension,
        sample_count: u32,
    },
}

impl fmt::Display for ClearTextureError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Self::MissingAspect { format, aspect } => write!(
                f,
                "CommandEncoder::clear_texture: texture format {format:?} lacks aspect {aspect:?}",
            ),
            Self::InvalidMipRange { mips, base, count } => write!(
                f,
                "CommandEncoder::clear_texture: mip range base={base} count={count:?} is outside 0..{mips}",
            ),
            Self::InvalidLayerRange {
                layers,
                base,
                count,
            } => write!(
                f,
                "CommandEncoder::clear_texture: layer range base={base} count={count:?} is outside 0..{layers}",
            ),
            Self::NoValidClearMode {
                format,
                dimension,
                sample_count,
            } => write!(
                f,
                "CommandEncoder::clear_texture: texture ({format:?}, {dimension:?}, sample_count={sample_count}) cannot be cleared without RenderTarget usage",
            ),
        }
    }
}

fn check_aspect(format: TextureFormat, aspect: TextureAspect) -> Result<ClearAspect, ClearTextureError> {
    let err = ClearTextureError::MissingAspect { format, aspect };
    if format.is_multi_planar_format() {
        return match aspect {
            TextureAspect::All => Ok(ClearAspect::Color),
            _ => format
                .aspect_specific_format(aspect)
                .map(|_| ClearAspect::Color)
                .ok_or(err),
        };
    }
    if format.is_depth_stencil_format() {
        let has_depth = format.has_depth_aspect();
        let has_stencil = format.has_stencil_aspect();
        return match aspect {
            TextureAspect::All => match (has_depth, has_stencil) {
                (true, true) => Ok(ClearAspect::DepthStencil),
                (true, false) => Ok(ClearAspect::Depth),
                (false, true) => Ok(ClearAspect::Stencil),
                (false, false) => Err(err),
            },
            TextureAspect::DepthOnly if has_depth => Ok(ClearAspect::Depth),
            TextureAspect::StencilOnly if has_stencil => Ok(ClearAspect::Stencil),
            _ => Err(err),
        };
    }
    match aspect {
        TextureAspect::All => Ok(ClearAspect::Color),
        _ => Err(err),
    }
}

fn check_subresource_range(base: u32, count: Option<u32>, total: u32) -> Option<Range<u32>> {
    match count {
        Some(0) => (base <= total).then_some(base..base),
        Some(n) => {
            let end = base.checked_add(n)?;
            (end <= total).then_some(base..end)
        }
        None => (base < total).then_some(base..total),
    }
}

fn select_clear_mode(target: ClearTarget) -> Result<ClearMode, ClearTextureError> {
    let err = ClearTextureError::NoValidClearMode {
        format: target.format,
        dimension: target.dimension,
        sample_count: target.sample_count,
    };
    if target.format.is_multi_planar_format() {
        return Err(err);
    }
    if target.has_render_target
        && target.dimension == TextureDimension::D2
        && !target.format.is_compressed()
        && target.format != TextureFormat::Rgb9e5Ufloat
    {
        return Ok(ClearMode::RenderPass);
    }
    if !target.format.is_depth_stencil_format() && target.sample_count == 1 {
        let Some(block_bytes) = target.format.block_copy_size(None) else {
            return Err(err);
        };
        let (block_width, block_height) = target.format.block_dimensions();
        return Ok(ClearMode::BufferCopy {
            block_bytes,
            block_width,
            block_height,
        });
    }
    Err(err)
}

/// Validates `range` against `target` and chooses the clear strategy.
///
/// Returns `Ok(None)` when `range` is valid but empty (`mip_level_count == Some(0)` or
/// `array_layer_count == Some(0)`), or `Err(ClearTextureError)` for any validation failure.
pub(crate) fn plan_clear_texture(
    target: ClearTarget,
    range: &ImageSubresourceRange,
) -> Result<Option<ClearPlan>, ClearTextureError> {
    let aspect = check_aspect(target.format, range.aspect)?;
    let mips = check_subresource_range(range.base_mip_level, range.mip_level_count, target.mips)
        .ok_or(ClearTextureError::InvalidMipRange {
            mips: target.mips,
            base: range.base_mip_level,
            count: range.mip_level_count,
        })?;
    let total_layers = target.array_layers();
    let layers = check_subresource_range(
        range.base_array_layer,
        range.array_layer_count,
        total_layers,
    )
    .ok_or(ClearTextureError::InvalidLayerRange {
        layers: total_layers,
        base: range.base_array_layer,
        count: range.array_layer_count,
    })?;
    let mode = select_clear_mode(target)?;
    if mips.is_empty() || layers.is_empty() {
        return Ok(None);
    }
    Ok(Some(ClearPlan {
        aspect,
        mode,
        mips,
        layers,
    }))
}

/// Virtual `(width, height, depth)` extent of `mip` for `dimension`.
pub(crate) fn mip_extent(base: Extent3d, dimension: TextureDimension, mip: u32) -> (u32, u32, u32) {
    let w = base.width.checked_shr(mip).unwrap_or(0).max(1);
    let h = if dimension == TextureDimension::D1 {
        1
    } else {
        base.height.checked_shr(mip).unwrap_or(0).max(1)
    };
    let d = if dimension == TextureDimension::D3 {
        base.depth_or_array_layers
            .checked_shr(mip)
            .unwrap_or(0)
            .max(1)
    } else {
        1
    };
    (w, h, d)
}

/// Computes the aligned `bytes_per_row` and strip height for zero-buffer copies of a mip of
/// width `mip_width` from a zero buffer of `zeros_len` bytes.
///
/// Aligns `bytes_per_row` to `lcm(4, block_bytes)` (matching Metal's 4-byte `buffer_copy_pitch`
/// and pixel/block alignment). Returns `None` if a single block row cannot fit in `zeros_len`.
pub(crate) fn buffer_copy_layout(
    mip_width: u32,
    block_bytes: u32,
    block_width: u32,
    block_height: u32,
    zeros_len: usize,
) -> Option<BufferCopyLayout> {
    if mip_width == 0 || block_bytes == 0 || block_width == 0 || block_height == 0 {
        return None;
    }
    let blocks_x = usize::try_from(mip_width.div_ceil(block_width)).ok()?;
    let block = usize::try_from(block_bytes).ok()?;
    let bh = usize::try_from(block_height).ok()?;
    let tight = blocks_x.checked_mul(block)?;
    let align = lcm(4, block)?;
    let bytes_per_row = tight.checked_next_multiple_of(align)?;
    if bytes_per_row > zeros_len {
        return None;
    }
    let block_rows = zeros_len / bytes_per_row;
    let strip_rows = block_rows.checked_mul(bh)?;
    Some(BufferCopyLayout {
        bytes_per_row,
        strip_rows,
    })
}

const fn gcd(mut a: usize, mut b: usize) -> usize {
    while b != 0 {
        let r = a % b;
        a = b;
        b = r;
    }
    a
}

const fn lcm(a: usize, b: usize) -> Option<usize> {
    let g = gcd(a, b);
    if g == 0 {
        return None;
    }
    (a / g).checked_mul(b)
}

#[cfg(test)]
#[path = "texture_clear_tests.rs"]
mod tests;
