//! DRM fourcc, explicit modifier, plane-count, and buffer layout validation for Linux dmabufs.
//!
//! Pure data and validation logic shared by `linux.rs` and cross-platform unit tests so format
//! mapping, `DRM_FORMAT_MOD_INVALID` rejection, multi-plane modifier binding selection, checked
//! stride/offset arithmetic, and `wgpu::Features` gating are verified on every host OS.

use super::{Format, Transfer};

/// Maximum memory planes permitted by `VK_EXT_image_drm_format_modifier` (`MEMORY_PLANE_0..3`).
pub(crate) const MAX_DMABUF_PLANES: usize = 4;
/// Maximum width or height (in pixels) accepted by `DmabufBuffer`.
pub(crate) const MAX_DMABUF_DIM: u32 = 16384;

/// `DRM_FORMAT_ARGB8888` (`AR24`): `[B, G, R, A]` bytes in memory (`VK_FORMAT_B8G8R8A8_UNORM`).
pub const DRM_FORMAT_ARGB8888: u32 = u32::from_le_bytes(*b"AR24");
/// `DRM_FORMAT_XRGB8888` (`XR24`): `[B, G, R, x]` opaque bytes in memory (`VK_FORMAT_B8G8R8A8_UNORM`, alpha forced to `1.0`).
pub const DRM_FORMAT_XRGB8888: u32 = u32::from_le_bytes(*b"XR24");
/// `DRM_FORMAT_ABGR8888` (`AB24`): `[R, G, B, A]` bytes in memory (`VK_FORMAT_R8G8B8A8_UNORM`).
pub const DRM_FORMAT_ABGR8888: u32 = u32::from_le_bytes(*b"AB24");
/// `DRM_FORMAT_XBGR8888` (`XB24`): `[R, G, B, x]` opaque bytes in memory (`VK_FORMAT_R8G8B8A8_UNORM`, alpha forced to `1.0`).
pub const DRM_FORMAT_XBGR8888: u32 = u32::from_le_bytes(*b"XB24");
/// `DRM_FORMAT_ABGR2101010` (`AB30`): little-endian `A2:B10:G10:R10` (`VK_FORMAT_A2B10G10R10_UNORM_PACK32`).
pub const DRM_FORMAT_ABGR2101010: u32 = u32::from_le_bytes(*b"AB30");
/// `DRM_FORMAT_XBGR2101010` (`XB30`): little-endian `x2:B10:G10:R10` opaque (`VK_FORMAT_A2B10G10R10_UNORM_PACK32`, alpha forced to `1.0`).
pub const DRM_FORMAT_XBGR2101010: u32 = u32::from_le_bytes(*b"XB30");
/// `DRM_FORMAT_ARGB2101010` (`AR30`): little-endian `A2:R10:G10:B10` (`VK_FORMAT_A2R10G10B10_UNORM_PACK32`).
pub const DRM_FORMAT_ARGB2101010: u32 = u32::from_le_bytes(*b"AR30");
/// `DRM_FORMAT_XRGB2101010` (`XR30`): little-endian `x2:R10:G10:B10` opaque (`VK_FORMAT_A2R10G10B10_UNORM_PACK32`, alpha forced to `1.0`).
pub const DRM_FORMAT_XRGB2101010: u32 = u32::from_le_bytes(*b"XR30");
/// `DRM_FORMAT_ABGR16161616F` (`AB4H`): `[R16f, G16f, B16f, A16f]` (`VK_FORMAT_R16G16B16A16_SFLOAT`).
pub const DRM_FORMAT_ABGR16161616F: u32 = u32::from_le_bytes(*b"AB4H");
/// `DRM_FORMAT_XBGR16161616F` (`XB4H`): `[R16f, G16f, B16f, x16f]` opaque (`VK_FORMAT_R16G16B16A16_SFLOAT`, alpha forced to `1.0`).
pub const DRM_FORMAT_XBGR16161616F: u32 = u32::from_le_bytes(*b"XB4H");
/// `DRM_FORMAT_NV12` (`NV12`): 8-bit 4:2:0 biplanar Y + interleaved CbCr (`VK_FORMAT_G8_B8R8_2PLANE_420_UNORM`).
pub const DRM_FORMAT_NV12: u32 = u32::from_le_bytes(*b"NV12");
/// `DRM_FORMAT_P010` (`P010`): 10-bit 4:2:0 biplanar left-aligned in `u16` (`VK_FORMAT_G10X6_B10X6R10X6_2PLANE_420_UNORM_3PACK16`).
pub const DRM_FORMAT_P010: u32 = u32::from_le_bytes(*b"P010");

/// `DRM_FORMAT_MOD_LINEAR` (`0`): explicit linear pitch layout.
pub const DRM_FORMAT_MOD_LINEAR: u64 = 0;
/// `DRM_FORMAT_MOD_INVALID` (`0x00ff_ffff_ffff_ffff`): implicit/invalid modifier sentinel.
///
/// Forbidden under `VK_EXT_image_drm_format_modifier` (`VkImageDrmFormatModifierExplicitCreateInfoEXT`);
/// Rune unconditionally rejects it on import and never includes it in `import_formats`.
pub const DRM_FORMAT_MOD_INVALID: u64 = 0x00ff_ffff_ffff_ffff;

/// Inline WGSL fullscreen triangle forcing alpha to `1.0` for opaque `XRGB`/`XBGR` formats
/// (paired with `wgpu::ColorWrites::ALPHA` so RGB channels copied from the dmabuf are untouched).
pub(crate) const ALPHA_FILL_WGSL: &str = "\
@vertex fn vs_fill(@builtin(vertex_index) vi: u32) -> @builtin(position) vec4<f32> {\n\
    let x = f32((vi & 1u) << 2u) - 1.0;\n\
    let y = f32((vi & 2u) << 1u) - 1.0;\n\
    return vec4<f32>(x, y, 0.0, 1.0);\n\
}\n\
@fragment fn fs_alpha_one() -> @location(0) vec4<f32> {\n\
    return vec4<f32>(0.0, 0.0, 0.0, 1.0);\n\
}\n";

/// Inline WGSL fullscreen triangle swapping R and B channels for `AR30`/`XR30` (`A2R10G10B10` ->
/// `Rgb10a2Unorm` / `A2B10G10R10`) after a raw 32-bit `vkCmdCopyImage` into a scratch texture.
pub(crate) const SWAP_RB_WGSL: &str = "\
@group(0) @binding(0) var src_tex: texture_2d<f32>;\n\
@vertex fn vs_swizzle(@builtin(vertex_index) vi: u32) -> @builtin(position) vec4<f32> {\n\
    let x = f32((vi & 1u) << 2u) - 1.0;\n\
    let y = f32((vi & 2u) << 1u) - 1.0;\n\
    return vec4<f32>(x, y, 0.0, 1.0);\n\
}\n\
@fragment fn fs_swap_rb(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {\n\
    let c = textureLoad(src_tex, vec2<i32>(pos.xy), 0);\n\
    return vec4<f32>(c.b, c.g, c.r, c.a);\n\
}\n\
@fragment fn fs_swap_rb_opaque(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {\n\
    let c = textureLoad(src_tex, vec2<i32>(pos.xy), 0);\n\
    return vec4<f32>(c.b, c.g, c.r, 1.0);\n\
}\n";

/// Distinct Vulkan formats queried for DRM format modifiers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(usize)]
pub(crate) enum VkFormatTag {
    B8G8R8A8Unorm = 0,
    R8G8B8A8Unorm = 1,
    A2B10G10R10UnormPack32 = 2,
    A2R10G10B10UnormPack32 = 3,
    R16G16B16A16Sfloat = 4,
    G8B8R82Plane420Unorm = 5,
    G10X6B10X6R10X62Plane420Unorm3Pack16 = 6,
}

impl VkFormatTag {
    pub(crate) const ALL: [Self; 7] = [
        Self::B8G8R8A8Unorm,
        Self::R8G8B8A8Unorm,
        Self::A2B10G10R10UnormPack32,
        Self::A2R10G10B10UnormPack32,
        Self::R16G16B16A16Sfloat,
        Self::G8B8R82Plane420Unorm,
        Self::G10X6B10X6R10X62Plane420Unorm3Pack16,
    ];

    pub(crate) const fn index(self) -> usize {
        self as usize
    }

    /// Whether DRM formats backed by this Vulkan format can be direct-sampled as a single-plane
    /// `wgpu::Texture` without a copy or channel-swap pass.
    pub(crate) const fn can_direct_sample(self) -> bool {
        matches!(
            self,
            Self::B8G8R8A8Unorm
                | Self::R8G8B8A8Unorm
                | Self::A2B10G10R10UnormPack32
                | Self::R16G16B16A16Sfloat
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PixelKind {
    Rgb8Or10 { bpp: u64 },
    Rgba16Float,
    Nv12,
    P010,
}

/// Static specification describing one supported DRM fourcc.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct DmabufFormatSpec {
    pub(crate) fourcc: u32,
    pub(crate) name: &'static str,
    pub(crate) vk_format: VkFormatTag,
    /// `wgpu::TextureFormat` passed to `texture_from_raw` / `create_texture_from_hal` for the
    /// `COPY_SRC`-only imported `VkImage`. For `AR30`/`XR30`, `vk_format` is
    /// `A2R10G10B10_UNORM_PACK32` and `hal_format` is `Rgb10a2Unorm` (same 32-bit block size for
    /// `vkCmdCopyImage`, followed by an exact R<->B swizzle pass).
    pub(crate) hal_format: wgpu::TextureFormat,
    /// Owned copy-target `wgpu::TextureFormat`s for `[plane0, plane1]` (repeated for 1-plane RGB).
    pub(crate) copy_formats: [wgpu::TextureFormat; 2],
    /// Number of logical color/YCbCr planes (`1` for packed RGB/f16, `2` for NV12/P010).
    pub(crate) logical_planes: u8,
    /// Whether the source has an unused `X` alpha channel that must be forced to `1.0`.
    pub(crate) opaque_alpha: bool,
    /// Whether R and B must be swapped after raw 32-bit copy (`AR30`/`XR30`).
    pub(crate) swap_rb: bool,
    /// Default transfer curve matching `native_surface::macos` conventions.
    pub(crate) default_transfer: Transfer,
    pub(crate) kind: PixelKind,
}

impl DmabufFormatSpec {
    pub(crate) const fn is_subsampled_420(&self) -> bool {
        matches!(self.kind, PixelKind::Nv12 | PixelKind::P010)
    }

    pub(crate) const fn needs_render_target(&self) -> bool {
        self.opaque_alpha || self.swap_rb
    }

    /// Whether this DRM format can be direct-sampled in place as `wgpu::TextureUses::RESOURCE`
    /// when the device supports linear-filterable `SAMPLED_IMAGE` for its explicit modifier
    /// (opaque `XRGB`/`XBGR` formats force alpha to `1.0` via `VkImageView` swizzle).
    pub(crate) const fn can_direct_sample(&self) -> bool {
        self.logical_planes == 1 && !self.swap_rb
    }

    /// Extra `wgpu::Features` (beyond `VULKAN_EXTERNAL_MEMORY_DMA_BUF`) required to wrap and copy
    /// this format on a `wgpu::Device`.
    pub(crate) const fn required_features(&self) -> wgpu::Features {
        match self.kind {
            PixelKind::Rgb8Or10 { .. } | PixelKind::Rgba16Float => wgpu::Features::empty(),
            PixelKind::Nv12 => wgpu::Features::TEXTURE_FORMAT_NV12,
            PixelKind::P010 => wgpu::Features::TEXTURE_FORMAT_P010.union(wgpu::Features::TEXTURE_FORMAT_16BIT_NORM),
        }
    }

    /// Corresponding `rune_media::native_surface::Format` for `Frame` / `ImportedSurface`.
    pub(crate) const fn surface_format(&self, full_range: bool) -> Format {
        match self.kind {
            PixelKind::Rgb8Or10 { .. } => Format::Bgra,
            PixelKind::Rgba16Float => Format::Rgba16Float,
            PixelKind::Nv12 => if full_range { Format::Nv12Full } else { Format::Nv12Video },
            PixelKind::P010 => if full_range { Format::P010Full } else { Format::P010Video },
        }
    }

    /// `(min_row_bytes, rows)` for linear plane `plane_index` at `size`, or `None` if out of range
    /// or arithmetic overflows.
    pub(crate) fn linear_plane_requirements(&self, size: [u32; 2], plane_index: usize) -> Option<(u64, u64)> {
        let w = u64::from(size[0]);
        let h = u64::from(size[1]);
        match (self.kind, plane_index) {
            (PixelKind::Rgb8Or10 { bpp }, 0) => Some((w.checked_mul(bpp)?, h)),
            (PixelKind::Rgba16Float, 0) => Some((w.checked_mul(8)?, h)),
            (PixelKind::Nv12, 0) => Some((w, h)),
            (PixelKind::Nv12, 1) => Some((w, h / 2)),
            (PixelKind::P010, 0) => Some((w.checked_mul(2)?, h)),
            (PixelKind::P010, 1) => Some((w.checked_mul(2)?, h / 2)),
            _ => None,
        }
    }

    /// Copy extent `[width, height]` in plane texels for logical plane `plane_index` (`0` or `1`).
    pub(crate) const fn plane_copy_extent(&self, size: [u32; 2], plane_index: usize) -> [u32; 2] {
        if plane_index == 1 && self.is_subsampled_420() {
            [size[0] / 2, size[1] / 2]
        } else {
            size
        }
    }
}

/// All DRM fourccs Rune can import on Linux (in advertisement order for `import_formats()`).
pub(crate) const SUPPORTED_FORMATS: &[DmabufFormatSpec] = &[
    DmabufFormatSpec {
        fourcc: DRM_FORMAT_ARGB8888,
        name: "ARGB8888",
        vk_format: VkFormatTag::B8G8R8A8Unorm,
        hal_format: wgpu::TextureFormat::Bgra8Unorm,
        copy_formats: [wgpu::TextureFormat::Bgra8Unorm; 2],
        logical_planes: 1,
        opaque_alpha: false,
        swap_rb: false,
        default_transfer: Transfer::Srgb,
        kind: PixelKind::Rgb8Or10 { bpp: 4 },
    },
    DmabufFormatSpec {
        fourcc: DRM_FORMAT_ABGR8888,
        name: "ABGR8888",
        vk_format: VkFormatTag::R8G8B8A8Unorm,
        hal_format: wgpu::TextureFormat::Rgba8Unorm,
        copy_formats: [wgpu::TextureFormat::Rgba8Unorm; 2],
        logical_planes: 1,
        opaque_alpha: false,
        swap_rb: false,
        default_transfer: Transfer::Srgb,
        kind: PixelKind::Rgb8Or10 { bpp: 4 },
    },
    DmabufFormatSpec {
        fourcc: DRM_FORMAT_XRGB8888,
        name: "XRGB8888",
        vk_format: VkFormatTag::B8G8R8A8Unorm,
        hal_format: wgpu::TextureFormat::Bgra8Unorm,
        copy_formats: [wgpu::TextureFormat::Bgra8Unorm; 2],
        logical_planes: 1,
        opaque_alpha: true,
        swap_rb: false,
        default_transfer: Transfer::Srgb,
        kind: PixelKind::Rgb8Or10 { bpp: 4 },
    },
    DmabufFormatSpec {
        fourcc: DRM_FORMAT_XBGR8888,
        name: "XBGR8888",
        vk_format: VkFormatTag::R8G8B8A8Unorm,
        hal_format: wgpu::TextureFormat::Rgba8Unorm,
        copy_formats: [wgpu::TextureFormat::Rgba8Unorm; 2],
        logical_planes: 1,
        opaque_alpha: true,
        swap_rb: false,
        default_transfer: Transfer::Srgb,
        kind: PixelKind::Rgb8Or10 { bpp: 4 },
    },
    DmabufFormatSpec {
        fourcc: DRM_FORMAT_ABGR2101010,
        name: "ABGR2101010",
        vk_format: VkFormatTag::A2B10G10R10UnormPack32,
        hal_format: wgpu::TextureFormat::Rgb10a2Unorm,
        copy_formats: [wgpu::TextureFormat::Rgb10a2Unorm; 2],
        logical_planes: 1,
        opaque_alpha: false,
        swap_rb: false,
        default_transfer: Transfer::Srgb,
        kind: PixelKind::Rgb8Or10 { bpp: 4 },
    },
    DmabufFormatSpec {
        fourcc: DRM_FORMAT_XBGR2101010,
        name: "XBGR2101010",
        vk_format: VkFormatTag::A2B10G10R10UnormPack32,
        hal_format: wgpu::TextureFormat::Rgb10a2Unorm,
        copy_formats: [wgpu::TextureFormat::Rgb10a2Unorm; 2],
        logical_planes: 1,
        opaque_alpha: true,
        swap_rb: false,
        default_transfer: Transfer::Srgb,
        kind: PixelKind::Rgb8Or10 { bpp: 4 },
    },
    DmabufFormatSpec {
        fourcc: DRM_FORMAT_ARGB2101010,
        name: "ARGB2101010",
        vk_format: VkFormatTag::A2R10G10B10UnormPack32,
        hal_format: wgpu::TextureFormat::Rgb10a2Unorm,
        copy_formats: [wgpu::TextureFormat::Rgb10a2Unorm; 2],
        logical_planes: 1,
        opaque_alpha: false,
        swap_rb: true,
        default_transfer: Transfer::Srgb,
        kind: PixelKind::Rgb8Or10 { bpp: 4 },
    },
    DmabufFormatSpec {
        fourcc: DRM_FORMAT_XRGB2101010,
        name: "XRGB2101010",
        vk_format: VkFormatTag::A2R10G10B10UnormPack32,
        hal_format: wgpu::TextureFormat::Rgb10a2Unorm,
        copy_formats: [wgpu::TextureFormat::Rgb10a2Unorm; 2],
        logical_planes: 1,
        opaque_alpha: true,
        swap_rb: true,
        default_transfer: Transfer::Srgb,
        kind: PixelKind::Rgb8Or10 { bpp: 4 },
    },
    DmabufFormatSpec {
        fourcc: DRM_FORMAT_ABGR16161616F,
        name: "ABGR16161616F",
        vk_format: VkFormatTag::R16G16B16A16Sfloat,
        hal_format: wgpu::TextureFormat::Rgba16Float,
        copy_formats: [wgpu::TextureFormat::Rgba16Float; 2],
        logical_planes: 1,
        opaque_alpha: false,
        swap_rb: false,
        default_transfer: Transfer::Linear,
        kind: PixelKind::Rgba16Float,
    },
    DmabufFormatSpec {
        fourcc: DRM_FORMAT_XBGR16161616F,
        name: "XBGR16161616F",
        vk_format: VkFormatTag::R16G16B16A16Sfloat,
        hal_format: wgpu::TextureFormat::Rgba16Float,
        copy_formats: [wgpu::TextureFormat::Rgba16Float; 2],
        logical_planes: 1,
        opaque_alpha: true,
        swap_rb: false,
        default_transfer: Transfer::Linear,
        kind: PixelKind::Rgba16Float,
    },
    DmabufFormatSpec {
        fourcc: DRM_FORMAT_NV12,
        name: "NV12",
        vk_format: VkFormatTag::G8B8R82Plane420Unorm,
        hal_format: wgpu::TextureFormat::NV12,
        copy_formats: [wgpu::TextureFormat::R8Unorm, wgpu::TextureFormat::Rg8Unorm],
        logical_planes: 2,
        opaque_alpha: false,
        swap_rb: false,
        default_transfer: Transfer::Bt709,
        kind: PixelKind::Nv12,
    },
    DmabufFormatSpec {
        fourcc: DRM_FORMAT_P010,
        name: "P010",
        vk_format: VkFormatTag::G10X6B10X6R10X62Plane420Unorm3Pack16,
        hal_format: wgpu::TextureFormat::P010,
        copy_formats: [wgpu::TextureFormat::R16Unorm, wgpu::TextureFormat::Rg16Unorm],
        logical_planes: 2,
        opaque_alpha: false,
        swap_rb: false,
        default_transfer: Transfer::Bt709,
        kind: PixelKind::P010,
    },
];

/// Looks up a supported DRM fourcc specification.
pub(crate) fn lookup_format(fourcc: u32) -> Option<&'static DmabufFormatSpec> {
    SUPPORTED_FORMATS.iter().find(|s| s.fourcc == fourcc)
}

/// Returns `true` when `modifier` is an explicit DRM modifier (never `DRM_FORMAT_MOD_INVALID`).
pub(crate) const fn is_explicit_modifier(modifier: u64) -> bool {
    modifier != DRM_FORMAT_MOD_INVALID
}

/// Computes `offset + stride * rows` without wrapping.
pub(crate) fn checked_plane_span(offset: u64, stride: u64, rows: u64) -> Result<u64, String> {
    let bytes = stride
        .checked_mul(rows)
        .ok_or_else(|| format!("dmabuf plane stride {stride} * {rows} rows overflows u64"))?;
    offset
        .checked_add(bytes)
        .ok_or_else(|| format!("dmabuf plane offset {offset} + {bytes} bytes overflows u64"))
}

/// Formats a fourcc as `0x34324241 ('AB24')` when all 4 bytes are printable ASCII, or `0x...`.
pub(crate) fn format_fourcc(fourcc: u32) -> String {
    let b = fourcc.to_le_bytes();
    if b.iter().all(|c| c.is_ascii_graphic() || *c == b' ') {
        format!("{fourcc:#x} ('{}{}{}{}')", b[0] as char, b[1] as char, b[2] as char, b[3] as char)
    } else {
        format!("{fourcc:#x}")
    }
}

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
        let sampled_ok = spec.can_direct_sample()
            && (self.supports_sampled_non_disjoint || self.supports_sampled_disjoint);
        copy_ok || sampled_ok
    }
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

/// Checks whether `device_features` enables everything required to import `spec`.
pub(crate) fn check_format_features(
    spec: &DmabufFormatSpec,
    device_features: wgpu::Features,
) -> Result<(), String> {
    if !device_features.contains(wgpu::Features::VULKAN_EXTERNAL_MEMORY_DMA_BUF) {
        return Err("this GPU device doesn't import dmabufs".into());
    }
    let required = spec.required_features();
    if !device_features.contains(required) {
        return Err(format!(
            "dmabuf format {} requires wgpu features {required:?} on this device",
            spec.name
        ));
    }
    Ok(())
}

/// Builds the deduplicated `(fourcc, modifier)` list returned by `import_formats()`.
pub(crate) fn build_import_formats<'a>(
    device_features: wgpu::Features,
    mut mods_for_vk: impl FnMut(VkFormatTag) -> &'a [ModifierProps],
) -> Vec<(u32, u64)> {
    if !device_features.contains(wgpu::Features::VULKAN_EXTERNAL_MEMORY_DMA_BUF) {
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
        .ok_or_else(|| format!("unsupported dmabuf format {}", format_fourcc(fourcc)))?;
    let [width, height] = size;
    if width == 0 || height == 0 || width > MAX_DMABUF_DIM || height > MAX_DMABUF_DIM {
        return Err(format!("dmabuf size must be 1..{MAX_DMABUF_DIM}"));
    }
    if spec.is_subsampled_420() && (!width.is_multiple_of(2) || !height.is_multiple_of(2)) {
        return Err(format!("dmabuf format {} requires even dimensions, got {width}x{height}", spec.name));
    }
    if planes.is_empty() || planes.len() > MAX_DMABUF_PLANES {
        return Err(format!("dmabuf plane count {} must be 1..={MAX_DMABUF_PLANES}", planes.len()));
    }
    let modifier = planes[0].modifier;
    if !is_explicit_modifier(modifier) {
        return Err(format!(
            "dmabuf modifier {modifier:#x} (DRM_FORMAT_MOD_INVALID) is implicit and forbidden under VK_EXT_image_drm_format_modifier; pass an explicit modifier from import_formats()"
        ));
    }
    for (i, plane) in planes.iter().enumerate().skip(1) {
        if plane.modifier != modifier {
            return Err(format!(
                "dmabuf plane {i} modifier {:#x} doesn't match plane 0 modifier {modifier:#x}",
                plane.modifier
            ));
        }
    }
    if modifier == DRM_FORMAT_MOD_LINEAR && planes.len() != usize::from(spec.logical_planes) {
        return Err(format!(
            "linear dmabuf format {} requires {} plane(s), got {}",
            spec.name,
            spec.logical_planes,
            planes.len()
        ));
    }
    for (i, plane) in planes.iter().enumerate() {
        if plane.fd_len <= 0 {
            return Err(format!("dmabuf plane {i} has invalid length {} bytes", plane.fd_len));
        }
        let fd_len = plane.fd_len as u64;
        if modifier == DRM_FORMAT_MOD_LINEAR {
            let (min_row, rows) = spec
                .linear_plane_requirements(size, i)
                .ok_or_else(|| format!("dmabuf plane {i} out of range for linear {}", spec.name))?;
            if u64::from(plane.stride) < min_row {
                return Err(format!(
                    "dmabuf plane {i} rows of {} bytes can't hold {min_row} bytes for {width}x{height} {}",
                    plane.stride, spec.name
                ));
            }
            let needed = checked_plane_span(u64::from(plane.offset), u64::from(plane.stride), rows)?;
            if fd_len < needed {
                return Err(format!("dmabuf plane {i} of {fd_len} bytes can't hold {needed}"));
            }
        } else {
            // Non-linear explicit modifiers (tiled, CCS/DCC auxiliary, clear-color, AFBC) may
            // legitimately use small or zero stride on metadata/compressed planes. Validate offset
            // bounds and overflow here; exact hardware allocation size (`requirements.size`) is
            // checked against the fd length at Vulkan import time.
            checked_plane_span(u64::from(plane.offset), u64::from(plane.stride), 1).map(|_| ())?;
            if u64::from(plane.offset) >= fd_len {
                return Err(format!(
                    "dmabuf plane {i} offset {} exceeds file length {fd_len}",
                    plane.offset
                ));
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
    /// Sample the imported `VkImage` directly in `SHADER_READ_ONLY_OPTIMAL`
    /// (`wgpu::TextureUses::RESOURCE`) with zero intermediate GPU copy. Opaque `XRGB`/`XBGR`
    /// formats force alpha to `1.0` via `VkImageView` component swizzle.
    DirectSample { opaque_alpha: bool },
    /// Fallback: copy from a `TRANSFER_SRC`-only imported `VkImage` into a 3-slot pooled
    /// `wgpu::Texture` (used for `NV12`/`P010`, `AR30`/`XR30` R<->B swizzle, or modifiers lacking
    /// linear-filterable `SAMPLED_IMAGE` importability).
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
/// 1. [`ImportMode::DirectSample`] when `spec.can_direct_sample()` and the modifier supports
///    linear-filterable `SAMPLED_IMAGE` importability for the buffer's backing layout.
/// 2. [`ImportMode::Copy`] when the modifier supports `TRANSFER_SRC` importability.
pub(crate) fn plan_import(
    spec: &DmabufFormatSpec,
    modifier: u64,
    plane_count: usize,
    same_backing: bool,
    supported_modifiers: &[ModifierProps],
    device_features: wgpu::Features,
) -> Result<ImportPlan, String> {
    check_format_features(spec, device_features)?;
    if !is_explicit_modifier(modifier) {
        return Err(format!(
            "dmabuf modifier {modifier:#x} (DRM_FORMAT_MOD_INVALID) is implicit and forbidden under VK_EXT_image_drm_format_modifier"
        ));
    }
    let props = supported_modifiers
        .iter()
        .find(|p| p.modifier == modifier)
        .ok_or_else(|| {
            format!(
                "dmabuf modifier {modifier:#x} isn't supported for {} ({}) on this GPU device",
                spec.name,
                format_fourcc(spec.fourcc)
            )
        })?;
    if plane_count != props.plane_count as usize {
        return Err(format!(
            "dmabuf format {} with modifier {modifier:#x} expects {} plane(s), got {plane_count}",
            spec.name, props.plane_count
        ));
    }
    if spec.can_direct_sample()
        && let Some(binding) = select_binding(
            plane_count,
            same_backing,
            props.supports_sampled_non_disjoint,
            props.supports_sampled_disjoint,
        )
    {
        return Ok(ImportPlan {
            binding,
            mode: ImportMode::DirectSample { opaque_alpha: spec.opaque_alpha },
        });
    }
    if let Some(binding) = select_binding(
        plane_count,
        same_backing,
        props.supports_non_disjoint,
        props.supports_disjoint,
    ) {
        return Ok(ImportPlan { binding, mode: ImportMode::Copy });
    }
    if plane_count == 1 {
        Err(format!(
            "dmabuf format {} with modifier {modifier:#x} isn't importable as a single plane",
            spec.name
        ))
    } else {
        Err(format!(
            "dmabuf format {} with modifier {modifier:#x} requires a shared backing fd (device doesn't support VK_IMAGE_CREATE_DISJOINT_BIT for this modifier)",
            spec.name
        ))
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
    device_features: wgpu::Features,
) -> Result<BindingPlan, String> {
    plan_import(spec, modifier, plane_count, same_backing, supported_modifiers, device_features)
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