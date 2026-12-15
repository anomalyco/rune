//! Cross-backend mip-chain generator for compositor textures (2D, 2D array, cube, cube array, and
//! 3D on Apple Metal).
//!
//! On Rune's native Apple Metal backend (`metal-backend`), linear filterable color-renderable
//! formats encode a single hardware blit (`-[MTLBlitCommandEncoder generateMipmapsForTexture:]`)
//! with zero shader compilation, zero render pipelines, and no `RENDER_ATTACHMENT` requirement.
//! On `wgpu` backends (Metal, Vulkan, DX12, GLES, WebGPU) — and for sRGB 2D/array/cube textures
//! on native Metal, so averaging runs in hardware-decoded linear space — [`MipmapGenerator`]
//! encodes cached bilinear fullscreen-triangle render passes across every array layer and mip.

use std::error::Error;
use std::fmt;

use crate::{
    AddressMode, BindGroupDescriptor, BindGroupEntry, BindGroupLayout, BindGroupLayoutDescriptor,
    BindGroupLayoutEntry, BindingResource, BindingType, Color, ColorTargetState, ColorWrites,
    CommandEncoder, Device, Features, FilterMode, FragmentState, LoadOp, MipmapFilterMode,
    Operations, PipelineLayout, PipelineLayoutDescriptor, RenderPassColorAttachment,
    RenderPassDescriptor, RenderPipeline, RenderPipelineDescriptor, Sampler, SamplerBindingType,
    SamplerDescriptor, ShaderModule, ShaderModuleDescriptor, ShaderSource, ShaderStages, StoreOp,
    Texture, TextureDimension, TextureFormat, TextureSampleType, TextureUsages,
    TextureViewDescriptor, TextureViewDimension, VertexState,
};

/// Minimum usages required by the render-pass bilinear downsample path.
pub const RENDER_DOWNSAMPLE_USAGES: TextureUsages =
    TextureUsages::TEXTURE_BINDING.union(TextureUsages::RENDER_ATTACHMENT);

pub(crate) const DOWNSAMPLE_WGSL: &str = r#"
struct VsOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
}

@vertex
fn vs_main(@builtin(vertex_index) idx: u32) -> VsOut {
    let x = f32((idx & 1u) << 2u) - 1.0;
    let y = f32((idx & 2u) << 1u) - 1.0;
    var out: VsOut;
    out.pos = vec4<f32>(x, y, 0.0, 1.0);
    out.uv = vec2<f32>(x * 0.5 + 0.5, 0.5 - y * 0.5);
    return out;
}

@group(0) @binding(0) var src_tex: texture_2d<f32>;
@group(0) @binding(1) var src_sampler: sampler;

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    return textureSampleLevel(src_tex, src_sampler, in.uv, 0.0);
}
"#;

/// Reason a texture's mip chain could not be generated.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MipmapError {
    /// Pixel format is not both filterable and color-renderable on the chosen path for the
    /// device's enabled features (for example integer, depth/stencil, compressed, multi-planar,
    /// `Rgb9e5Ufloat`, 32-bit float without `FLOAT32_FILTERABLE`, `Rg11b10Ufloat` without
    /// `RG11B10UFLOAT_RENDERABLE`, or sRGB on the blit-only `metal::generate_mipmaps` entry point).
    UnsupportedFormat(TextureFormat),
    /// Texture dimension does not support mipmap generation on the chosen path (`1D` is never
    /// supported; `3D` is supported on native Metal's hardware blit path only).
    UnsupportedDimension(TextureDimension),
    /// Multisampled textures (`sample_count > 1`) cannot have mip chains generated.
    Multisampled(u32),
    /// The render-pass downsample path requires `TEXTURE_BINDING | RENDER_ATTACHMENT`.
    MissingUsage {
        required: TextureUsages,
        actual: TextureUsages,
    },
    /// The underlying GPU texture handle is invalid (for example, allocation failed inside an
    /// error scope).
    InvalidTexture,
    /// The device, command encoder, and texture do not belong to the same GPU device.
    DeviceMismatch,
}

impl fmt::Display for MipmapError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Self::UnsupportedFormat(format) => write!(
                f,
                "generate_mipmaps: texture format {format:?} is not supported for mipmap generation with the enabled device features",
            ),
            Self::UnsupportedDimension(dim) => write!(
                f,
                "generate_mipmaps: texture dimension {dim:?} is not supported on this mipmap path",
            ),
            Self::Multisampled(samples) => write!(
                f,
                "generate_mipmaps: multisampled texture (sample_count={samples}) cannot have mipmaps generated",
            ),
            Self::MissingUsage { required, actual } => write!(
                f,
                "generate_mipmaps: render-pass downsample requires usages {required:?}, got {actual:?}",
            ),
            Self::InvalidTexture => write!(
                f,
                "generate_mipmaps: texture handle is invalid",
            ),
            Self::DeviceMismatch => write!(
                f,
                "generate_mipmaps: device, command encoder, and texture belong to different devices",
            ),
        }
    }
}

impl Error for MipmapError {}

/// Execution strategy chosen by [`select_strategy`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Strategy {
    /// Native Metal `-[MTLBlitCommandEncoder generateMipmapsForTexture:]`.
    MetalBlit,
    /// Cached linear-filtered fullscreen-triangle render passes across all layers and mips.
    RenderPass,
}

/// Capability classification shared across mipmap strategy selection and native Metal format
/// tables (`crate::features`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TextureFormatClass {
    ColorLinearFull,
    Rgb10a2Unorm,
    ColorSrgb,
    Rg11b10Ufloat,
    Float32Single,
    Float32Multi,
    Int32Single,
    IntColor,
    Rgb10a2Uint,
    DepthStencil,
    SampleCopyFilter,
    Norm16Unorm,
    Norm16Snorm,
    UnmappedOther,
}

/// Classifies `format` exhaustively without a wildcard so new upstream `wgpu::TextureFormat`
/// variants fail to compile until audited.
macro_rules! classify_texture_format_impl {
    ($format:expr, $tf:ident) => {{
    use $tf as Tf;
    use TextureFormatClass as C;
    match $format {
        Tf::R8Unorm
        | Tf::R8Snorm
        | Tf::Rg8Unorm
        | Tf::Rg8Snorm
        | Tf::Rgba8Unorm
        | Tf::Rgba8Snorm
        | Tf::Bgra8Unorm
        | Tf::R16Float
        | Tf::Rg16Float
        | Tf::Rgba16Float => C::ColorLinearFull,
        Tf::Rgb10a2Unorm => C::Rgb10a2Unorm,
        Tf::Rgba8UnormSrgb | Tf::Bgra8UnormSrgb => C::ColorSrgb,
        Tf::Rg11b10Ufloat => C::Rg11b10Ufloat,
        Tf::R32Float => C::Float32Single,
        Tf::Rg32Float | Tf::Rgba32Float => C::Float32Multi,
        Tf::R32Uint | Tf::R32Sint => C::Int32Single,
        Tf::R8Uint
        | Tf::R8Sint
        | Tf::Rg8Uint
        | Tf::Rg8Sint
        | Tf::Rgba8Uint
        | Tf::Rgba8Sint
        | Tf::R16Uint
        | Tf::R16Sint
        | Tf::Rg16Uint
        | Tf::Rg16Sint
        | Tf::Rgba16Uint
        | Tf::Rgba16Sint
        | Tf::Rg32Uint
        | Tf::Rg32Sint
        | Tf::Rgba32Uint
        | Tf::Rgba32Sint => C::IntColor,
        Tf::Rgb10a2Uint => C::Rgb10a2Uint,
        Tf::Stencil8
        | Tf::Depth16Unorm
        | Tf::Depth24Plus
        | Tf::Depth24PlusStencil8
        | Tf::Depth32Float
        | Tf::Depth32FloatStencil8 => C::DepthStencil,
        Tf::Rgb9e5Ufloat
        | Tf::Bc1RgbaUnorm
        | Tf::Bc1RgbaUnormSrgb
        | Tf::Bc2RgbaUnorm
        | Tf::Bc2RgbaUnormSrgb
        | Tf::Bc3RgbaUnorm
        | Tf::Bc3RgbaUnormSrgb
        | Tf::Bc4RUnorm
        | Tf::Bc4RSnorm
        | Tf::Bc5RgUnorm
        | Tf::Bc5RgSnorm
        | Tf::Bc6hRgbUfloat
        | Tf::Bc6hRgbFloat
        | Tf::Bc7RgbaUnorm
        | Tf::Bc7RgbaUnormSrgb
        | Tf::Etc2Rgb8Unorm
        | Tf::Etc2Rgb8UnormSrgb
        | Tf::Etc2Rgb8A1Unorm
        | Tf::Etc2Rgb8A1UnormSrgb
        | Tf::Etc2Rgba8Unorm
        | Tf::Etc2Rgba8UnormSrgb
        | Tf::EacR11Unorm
        | Tf::EacR11Snorm
        | Tf::EacRg11Unorm
        | Tf::EacRg11Snorm
        | Tf::Astc { .. } => C::SampleCopyFilter,
        Tf::R16Unorm | Tf::Rg16Unorm | Tf::Rgba16Unorm => C::Norm16Unorm,
        Tf::R16Snorm | Tf::Rg16Snorm | Tf::Rgba16Snorm => C::Norm16Snorm,
        Tf::R64Uint | Tf::NV12 | Tf::P010 => C::UnmappedOther,
    }
    }};
}

pub(crate) const fn classify_texture_format(format: TextureFormat) -> TextureFormatClass {
    classify_texture_format_impl!(format, TextureFormat)
}

#[cfg(all(not(wgpu_backend), not(target_arch = "wasm32"), any(test, all(target_vendor = "apple", feature = "metal-backend"))))]
pub(crate) const fn classify_wgpu_texture_format(format: wgpu::TextureFormat) -> TextureFormatClass {
    use wgpu::TextureFormat as WgpuTf;
    classify_texture_format_impl!(format, WgpuTf)
}

/// Whether `format` is supported by Metal's hardware blit `generateMipmapsForTexture:` when
/// `features` are enabled on the device.
///
/// Backed by the exhaustive [`classify_texture_format`] table so new upstream
/// `wgpu::TextureFormat` variants fail to compile until audited. Excludes sRGB formats
/// (`Rgba8UnormSrgb`, `Bgra8UnormSrgb`) due to Metal GPU-family sRGB mipgen restrictions;
/// [`MipmapGenerator`] handles 2D/array/cube sRGB textures via hardware-linear-decoded
/// render-pass downsampling instead.
pub fn supports_metal_blit_format(format: TextureFormat, features: Features) -> bool {
    use TextureFormatClass as C;
    match classify_texture_format(format) {
        C::ColorLinearFull | C::Rgb10a2Unorm => true,
        C::Rg11b10Ufloat => features.contains(Features::RG11B10UFLOAT_RENDERABLE),
        C::Float32Single | C::Float32Multi => features.contains(Features::FLOAT32_FILTERABLE),
        C::ColorSrgb
        | C::Int32Single
        | C::IntColor
        | C::Rgb10a2Uint
        | C::DepthStencil
        | C::SampleCopyFilter
        | C::Norm16Unorm
        | C::Norm16Snorm
        | C::UnmappedOther => false,
    }
}

/// Whether `format` is supported by the bilinear render-pass downsample path when `features` are
/// enabled on the device.
pub fn supports_render_downsample_format(format: TextureFormat, features: Features) -> bool {
    if supports_metal_blit_format(format, features) {
        return true;
    }
    match classify_texture_format(format) {
        TextureFormatClass::ColorSrgb => true,
        TextureFormatClass::Norm16Unorm | TextureFormatClass::Norm16Snorm => {
            features.contains(Features::TEXTURE_FORMAT_16BIT_NORM)
        }
        _ => false,
    }
}

/// Validates a texture for Metal's blit `generateMipmapsForTexture:` path alone.
#[cfg_attr(
    not(any(test, all(target_vendor = "apple", feature = "metal-backend"))),
    allow(dead_code)
)]
pub(crate) fn validate_metal_blit(
    format: TextureFormat,
    dimension: TextureDimension,
    sample_count: u32,
    features: Features,
) -> Result<(), MipmapError> {
    if sample_count > 1 {
        return Err(MipmapError::Multisampled(sample_count));
    }
    if dimension == TextureDimension::D1 {
        return Err(MipmapError::UnsupportedDimension(dimension));
    }
    if !supports_metal_blit_format(format, features) {
        return Err(MipmapError::UnsupportedFormat(format));
    }
    Ok(())
}

/// Selects whether to run Metal's blit path or the cached render-pass downsample path.
///
/// Returns `Ok(None)` when the texture is valid and already has `mip_level_count <= 1`.
pub(crate) fn select_strategy(
    native_metal: bool,
    format: TextureFormat,
    dimension: TextureDimension,
    sample_count: u32,
    mip_level_count: u32,
    usage: TextureUsages,
    features: Features,
) -> Result<Option<Strategy>, MipmapError> {
    if sample_count > 1 {
        return Err(MipmapError::Multisampled(sample_count));
    }
    if dimension == TextureDimension::D1 {
        return Err(MipmapError::UnsupportedDimension(dimension));
    }
    if native_metal && supports_metal_blit_format(format, features) {
        return Ok((mip_level_count > 1).then_some(Strategy::MetalBlit));
    }
    if !supports_render_downsample_format(format, features) {
        return Err(MipmapError::UnsupportedFormat(format));
    }
    if dimension != TextureDimension::D2 {
        return Err(MipmapError::UnsupportedDimension(dimension));
    }
    if mip_level_count <= 1 {
        return Ok(None);
    }
    if !usage.contains(RENDER_DOWNSAMPLE_USAGES) {
        return Err(MipmapError::MissingUsage {
            required: RENDER_DOWNSAMPLE_USAGES,
            actual: usage,
        });
    }
    Ok(Some(Strategy::RenderPass))
}

#[derive(Debug)]
struct DownsampleCache {
    shader: ShaderModule,
    sampler: Sampler,
    bind_group_layout: BindGroupLayout,
    pipeline_layout: PipelineLayout,
    /// One pipeline per target format; a generator sees one or two formats, so a linear scan of
    /// a small `Vec` beats SipHash-hashing `TextureFormat` on every lookup.
    pipelines: Vec<(TextureFormat, RenderPipeline)>,
}

impl DownsampleCache {
    fn new(device: &Device) -> Self {
        let shader = device.create_shader_module(ShaderModuleDescriptor {
            label: Some("rune_gpu mipmap downsample shader"),
            source: ShaderSource::Wgsl(DOWNSAMPLE_WGSL.into()),
        });
        let sampler = device.create_sampler(&SamplerDescriptor {
            label: Some("rune_gpu mipmap linear sampler"),
            address_mode_u: AddressMode::ClampToEdge,
            address_mode_v: AddressMode::ClampToEdge,
            address_mode_w: AddressMode::ClampToEdge,
            mag_filter: FilterMode::Linear,
            min_filter: FilterMode::Linear,
            mipmap_filter: MipmapFilterMode::Nearest,
            ..Default::default()
        });
        let bind_group_layout = device.create_bind_group_layout(&BindGroupLayoutDescriptor {
            label: Some("rune_gpu mipmap bgl"),
            entries: &[
                BindGroupLayoutEntry {
                    binding: 0,
                    visibility: ShaderStages::FRAGMENT,
                    ty: BindingType::Texture {
                        sample_type: TextureSampleType::Float { filterable: true },
                        view_dimension: TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                BindGroupLayoutEntry {
                    binding: 1,
                    visibility: ShaderStages::FRAGMENT,
                    ty: BindingType::Sampler(SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });
        let pipeline_layout = device.create_pipeline_layout(&PipelineLayoutDescriptor {
            label: Some("rune_gpu mipmap pipeline layout"),
            bind_group_layouts: &[Some(&bind_group_layout)],
            immediate_size: 0,
        });
        Self {
            shader,
            sampler,
            bind_group_layout,
            pipeline_layout,
            pipelines: Vec::new(),
        }
    }

    fn ensure_pipeline(&mut self, device: &Device, format: TextureFormat) {
        if self.pipelines.iter().any(|(f, _)| *f == format) {
            return;
        }
        let shader = &self.shader;
        let layout = &self.pipeline_layout;
        let pipeline = device.create_render_pipeline(&RenderPipelineDescriptor {
            label: Some("rune_gpu mipmap downsample pipeline"),
            layout: Some(layout),
            vertex: VertexState {
                module: shader,
                entry_point: Some("vs_main"),
                compilation_options: Default::default(),
                buffers: &[],
            },
            fragment: Some(FragmentState {
                module: shader,
                entry_point: Some("fs_main"),
                compilation_options: Default::default(),
                targets: &[Some(ColorTargetState {
                    format,
                    blend: None,
                    write_mask: ColorWrites::ALL,
                })],
            }),
            primitive: Default::default(),
            depth_stencil: None,
            multisample: Default::default(),
            multiview_mask: None,
            cache: None,
        });
        self.pipelines.push((format, pipeline));
    }
}

/// Reusable, lazily initialized mip-chain generator covering both Rune's native Apple Metal
/// backend and `wgpu` backends.
///
/// Constructing a `MipmapGenerator` allocates no GPU resources. When every generated texture uses
/// a linear format on Rune's native Metal backend, zero shaders or render pipelines are ever
/// compiled.
#[derive(Debug)]
pub struct MipmapGenerator {
    device: Device,
    cache: Option<DownsampleCache>,
}

impl MipmapGenerator {
    /// Creates a generator bound to `device` without allocating GPU shaders or pipelines yet.
    #[must_use]
    pub fn new(device: &Device) -> Self {
        crate::register_effects_metallib();
        Self {
            device: device.clone(),
            cache: None,
        }
    }

    /// Number of per-format render-pass downsample pipelines compiled so far (`0` when only the
    /// native Metal blit fast path has been used).
    #[must_use]
    pub fn cached_pipeline_count(&self) -> usize {
        self.cache.as_ref().map_or(0, |c| c.pipelines.len())
    }

    /// Generates mip levels `1..texture.mip_level_count()` from mip 0 across every array layer or
    /// cube face (and depth slice for 3D textures on native Metal).
    ///
    /// Returns `Ok(())` without encoding anything when `texture` is valid and has only 1 mip
    /// level. Returns `Err(MipmapError)` instead of panicking for unsupported formats,
    /// dimensions, sample counts, missing usages, invalid textures, or cross-device handles.
    pub fn generate(
        &mut self,
        encoder: &mut CommandEncoder,
        texture: &Texture,
    ) -> Result<(), MipmapError> {
        let native_metal = is_native_metal_device(&self.device, encoder, texture)?;
        let strategy = select_strategy(
            native_metal,
            texture.format(),
            texture.dimension(),
            texture.sample_count(),
            texture.mip_level_count(),
            texture.usage(),
            self.device.features(),
        )?;
        let Some(strategy) = strategy else {
            return Ok(());
        };
        match strategy {
            Strategy::MetalBlit => {
                #[cfg(all(target_vendor = "apple", feature = "metal-backend"))]
                {
                    let encoded = crate::metal::generate_mipmaps(encoder, texture)?;
                    debug_assert!(encoded, "native Metal strategy selected for non-Metal handles");
                    Ok(())
                }
                #[cfg(not(all(target_vendor = "apple", feature = "metal-backend")))]
                {
                    Err(MipmapError::UnsupportedFormat(texture.format()))
                }
            }
            Strategy::RenderPass => {
                #[cfg(all(target_vendor = "apple", feature = "metal-backend"))]
                if native_metal && !crate::metal::texture_is_valid(texture) {
                    return Err(MipmapError::InvalidTexture);
                }
                let cache = self
                    .cache
                    .get_or_insert_with(|| DownsampleCache::new(&self.device));
                cache.ensure_pipeline(&self.device, texture.format());
                let format = texture.format();
                let Some((_, pipeline)) = cache.pipelines.iter().find(|(f, _)| *f == format) else {
                    return Err(MipmapError::UnsupportedFormat(texture.format()));
                };
                let layers = texture.depth_or_array_layers();
                let mips = texture.mip_level_count();
                for layer in 0..layers {
                    for mip in 1..mips {
                        let src_view = texture.create_view(&TextureViewDescriptor {
                            label: Some("rune_gpu mipmap src"),
                            dimension: Some(TextureViewDimension::D2),
                            base_mip_level: mip - 1,
                            mip_level_count: Some(1),
                            base_array_layer: layer,
                            array_layer_count: Some(1),
                            ..Default::default()
                        });
                        let dst_view = texture.create_view(&TextureViewDescriptor {
                            label: Some("rune_gpu mipmap dst"),
                            dimension: Some(TextureViewDimension::D2),
                            base_mip_level: mip,
                            mip_level_count: Some(1),
                            base_array_layer: layer,
                            array_layer_count: Some(1),
                            ..Default::default()
                        });
                        let bind_group = self.device.create_bind_group(&BindGroupDescriptor {
                            label: Some("rune_gpu mipmap bg"),
                            layout: &cache.bind_group_layout,
                            entries: &[
                                BindGroupEntry {
                                    binding: 0,
                                    resource: BindingResource::TextureView(&src_view),
                                },
                                BindGroupEntry {
                                    binding: 1,
                                    resource: BindingResource::Sampler(&cache.sampler),
                                },
                            ],
                        });
                        let mut pass = encoder.begin_render_pass(&RenderPassDescriptor {
                            label: Some("rune_gpu mipmap downsample"),
                            color_attachments: &[Some(RenderPassColorAttachment {
                                view: &dst_view,
                                depth_slice: None,
                                resolve_target: None,
                                ops: Operations {
                                    load: LoadOp::Clear(Color::TRANSPARENT),
                                    store: StoreOp::Store,
                                },
                            })],
                            ..Default::default()
                        });
                        pass.set_pipeline(pipeline);
                        pass.set_bind_group(0, &bind_group, &[]);
                        pass.draw(0..3, 0..1);
                    }
                }
                Ok(())
            }
        }
    }
}

/// One-call helper that fills mip levels `1..texture.mip_level_count()` from mip 0 across every
/// array layer or cube face (and depth slice for 3D textures on native Metal).
///
/// On Rune's native Metal backend with linear filterable color-renderable formats, this encodes a
/// single `generateMipmapsForTexture:` blit with zero pipeline allocation. For repeated per-frame
/// generation on `wgpu` backends (or sRGB textures), reuse a [`MipmapGenerator`] to cache
/// per-format downsample pipelines.
pub fn generate_mipmaps(
    device: &Device,
    encoder: &mut CommandEncoder,
    texture: &Texture,
) -> Result<(), MipmapError> {
    MipmapGenerator::new(device).generate(encoder, texture)
}

fn is_native_metal_device(
    device: &Device,
    encoder: &CommandEncoder,
    texture: &Texture,
) -> Result<bool, MipmapError> {
    #[cfg(all(target_vendor = "apple", feature = "metal-backend"))]
    {
        crate::metal::check_same_native_device(device, encoder, texture)
    }
    #[cfg(not(all(target_vendor = "apple", feature = "metal-backend")))]
    {
        let _ = (device, encoder, texture);
        Ok(false)
    }
}

#[cfg(test)]
#[path = "mipmap_tests.rs"]
mod tests;
