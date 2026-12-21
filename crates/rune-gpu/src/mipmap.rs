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
use std::sync::atomic::{AtomicU64, Ordering};

use crate::{
    AddressMode, BindGroup, BindGroupDescriptor, BindGroupEntry, BindGroupLayout,
    BindGroupLayoutDescriptor, BindGroupLayoutEntry, BindingResource, BindingType, Color,
    ColorTargetState, ColorWrites, CommandEncoder, Device, DeviceKey, Features, FilterMode,
    FragmentState, LoadOp, MipmapFilterMode, Operations, PipelineLayout, PipelineLayoutDescriptor,
    RenderPassColorAttachment, RenderPassDescriptor, RenderPipeline, RenderPipelineDescriptor,
    Sampler, SamplerBindingType, SamplerDescriptor, ShaderModule, ShaderModuleDescriptor,
    ShaderSource, ShaderStages, StoreOp, Texture, TextureDimension, TextureFormat,
    TextureSampleType, TextureUsages, TextureView, TextureViewDescriptor, TextureViewDimension,
    VertexState,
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

static NEXT_DOWNSAMPLE_CACHE_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Debug)]
struct DownsampleCache {
    id: u64,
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
            id: NEXT_DOWNSAMPLE_CACHE_ID.fetch_add(1, Ordering::Relaxed),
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct MipmapChainKey {
    device: DeviceKey,
    cache_id: u64,
    format: TextureFormat,
    mip_level_count: u32,
    array_layers: u32,
}

impl MipmapChainKey {
    fn for_texture(device: DeviceKey, cache_id: u64, texture: &Texture) -> Self {
        Self { device, cache_id, format: texture.format(), mip_level_count: texture.mip_level_count(), array_layers: texture.depth_or_array_layers() }
    }
}

#[derive(Debug)]
struct CachedMipmapChain {
    key: MipmapChainKey,
    /// Single-mip 2D views indexed by `layer * mip_level_count + mip` (`M` views per layer).
    views: Vec<TextureView>,
    /// Source-mip bind groups indexed by `layer * (mip_level_count - 1) + (mip - 1)`.
    bind_groups: Vec<BindGroup>,
}

impl CachedMipmapChain {
    fn handles_valid(&self) -> bool {
        self.views.iter().all(view_is_valid) && self.bind_groups.iter().all(bind_group_is_valid)
    }
}

/// Opaque per-texture cache of deduplicated single-mip views and downsample bind groups reused
/// across repeated [`MipmapGenerator::generate_cached`] calls on the render-pass path.
///
/// Stays empty (zero allocations) on native Metal's hardware blit path and for textures with
/// `mip_level_count <= 1`. Invalidated automatically when called with a different texture, device,
/// or generator downsample cache, and releases its GPU handles on drop.
#[derive(Debug, Default)]
pub struct MipmapChain {
    entry: Option<Box<CachedMipmapChain>>,
}

impl MipmapChain {
    /// Returns `true` when no render-pass views or bind groups are currently cached.
    #[inline]
    #[must_use]
    pub fn is_empty(&self) -> bool { self.entry.is_none() }

    /// Releases any cached views and bind groups.
    #[inline]
    pub fn clear(&mut self) { self.entry = None; }

    fn matches(&self, device: DeviceKey, cache_id: u64, texture: &Texture) -> bool {
        self.entry.as_deref().is_some_and(|entry| {
            entry.key == MipmapChainKey::for_texture(device, cache_id, texture)
                && entry.views.first().is_some_and(|view| view.texture() == texture)
                && entry.handles_valid()
        })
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
        self.generate_inner(encoder, texture, None)
    }

    /// Generates mip levels `1..texture.mip_level_count()` from mip 0, caching and reusing
    /// deduplicated single-mip views and downsample bind groups in `chain` on the render-pass path.
    ///
    /// Clears `chain` (leaving it empty with zero allocations) when `texture` has
    /// `mip_level_count <= 1`, when native Metal's hardware blit path is chosen, or on error.
    pub fn generate_cached(
        &mut self,
        encoder: &mut CommandEncoder,
        texture: &Texture,
        chain: &mut MipmapChain,
    ) -> Result<(), MipmapError> {
        let res = self.generate_inner(encoder, texture, Some(chain));
        if res.is_err() {
            chain.clear();
        }
        res
    }

    fn generate_inner(
        &mut self,
        encoder: &mut CommandEncoder,
        texture: &Texture,
        chain: Option<&mut MipmapChain>,
    ) -> Result<(), MipmapError> {
        let native_metal = is_native_metal_device(&self.device, encoder, texture)?;
        if !texture_is_valid(texture) {
            if let Some(chain) = chain { chain.clear(); }
            return Err(MipmapError::InvalidTexture);
        }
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
            if let Some(chain) = chain { chain.clear(); }
            return Ok(());
        };
        match strategy {
            Strategy::MetalBlit => {
                if let Some(chain) = chain { chain.clear(); }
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
                let (layers, mips) = (texture.depth_or_array_layers(), texture.mip_level_count());
                if layers == 0 {
                    if let Some(chain) = chain { chain.clear(); }
                    return Ok(());
                }
                // Reserve storage before initializing `DownsampleCache` so overflow/OOM fails cleanly.
                let cached_storage = match (&chain, &self.cache) {
                    (Some(chain), Some(cache)) if chain.matches(self.device.key(), cache.id, texture) => None,
                    (Some(_), _) => Some(reserve_chain_storage(layers, mips)?),
                    (None, _) => None,
                };
                let res = self.encode_render_pass(encoder, texture, chain, cached_storage);
                if res.is_err() {
                    // Drop `DownsampleCache` so a failed sampler or layout rebuilds on retry.
                    self.cache = None;
                }
                res
            }
        }
    }

    fn encode_render_pass(&mut self, encoder: &mut CommandEncoder, texture: &Texture, chain: Option<&mut MipmapChain>, cached_storage: Option<ChainStorage>) -> Result<(), MipmapError> {
        let format = texture.format();
        let cache = self.cache.get_or_insert_with(|| DownsampleCache::new(&self.device));
        cache.ensure_pipeline(&self.device, format);
        let cache: &DownsampleCache = cache;
        let Some((_, pipeline)) = cache.pipelines.iter().find(|(f, _)| *f == format) else {
            return Err(MipmapError::UnsupportedFormat(format));
        };
        if let Some(chain) = chain {
            if let Some(storage) = cached_storage {
                // Drop stale handles first so peak live views/bind groups do not double.
                chain.clear();
                let key = MipmapChainKey::for_texture(self.device.key(), cache.id, texture);
                chain.entry = Some(Box::new(build_chain(&self.device, cache, texture, key, storage)?));
            }
            if let Some(entry) = chain.entry.as_deref() {
                encode_cached_chain(encoder, pipeline, entry);
            }
            return Ok(());
        }
        for layer in 0..texture.depth_or_array_layers() {
            let mut prev_view = create_mip_view(texture, layer, 0)?;
            for mip in 1..texture.mip_level_count() {
                let dst_view = create_mip_view(texture, layer, mip)?;
                let bind_group = create_downsample_bind_group(&self.device, cache, &prev_view)?;
                encode_downsample_pass(encoder, pipeline, &bind_group, &dst_view);
                prev_view = dst_view;
            }
        }
        Ok(())
    }
}

type ChainStorage = (Vec<TextureView>, Vec<BindGroup>);

fn reserve_chain_storage(array_layers: u32, mip_level_count: u32) -> Result<ChainStorage, MipmapError> {
    let layers = usize::try_from(array_layers).map_err(|_| MipmapError::InvalidTexture)?;
    let mips = usize::try_from(mip_level_count).map_err(|_| MipmapError::InvalidTexture)?;
    let mips_minus_one = mips.checked_sub(1).ok_or(MipmapError::InvalidTexture)?;
    let view_count = layers.checked_mul(mips).ok_or(MipmapError::InvalidTexture)?;
    let bg_count = layers.checked_mul(mips_minus_one).ok_or(MipmapError::InvalidTexture)?;
    let (mut views, mut bind_groups) = (Vec::new(), Vec::new());
    views.try_reserve_exact(view_count).map_err(|_| MipmapError::InvalidTexture)?;
    bind_groups.try_reserve_exact(bg_count).map_err(|_| MipmapError::InvalidTexture)?;
    Ok((views, bind_groups))
}

fn build_chain(device: &Device, cache: &DownsampleCache, texture: &Texture, key: MipmapChainKey, (mut views, mut bind_groups): ChainStorage) -> Result<CachedMipmapChain, MipmapError> {
    for layer in 0..key.array_layers {
        let base = views.len();
        views.push(create_mip_view(texture, layer, 0)?);
        for mip in 1..key.mip_level_count {
            let dst_view = create_mip_view(texture, layer, mip)?;
            let src_view = &views[base + (mip - 1) as usize];
            bind_groups.push(create_downsample_bind_group(device, cache, src_view)?);
            views.push(dst_view);
        }
    }
    Ok(CachedMipmapChain { key, views, bind_groups })
}

fn encode_cached_chain(
    encoder: &mut CommandEncoder,
    pipeline: &RenderPipeline,
    entry: &CachedMipmapChain,
) {
    let layers = entry.key.array_layers as usize;
    let mips = entry.key.mip_level_count as usize;
    let mut bg_index = 0;
    for layer in 0..layers {
        let base = layer * mips;
        for mip in 1..mips {
            encode_downsample_pass(encoder, pipeline, &entry.bind_groups[bg_index], &entry.views[base + mip]);
            bg_index += 1;
        }
    }
}

fn create_mip_view(texture: &Texture, layer: u32, mip: u32) -> Result<TextureView, MipmapError> {
    let view = texture.create_view(&TextureViewDescriptor {
        label: Some("rune_gpu mipmap level"),
        dimension: Some(TextureViewDimension::D2),
        base_mip_level: mip, mip_level_count: Some(1),
        base_array_layer: layer, array_layer_count: Some(1),
        ..Default::default()
    });
    if view_is_valid(&view) { Ok(view) } else { Err(MipmapError::InvalidTexture) }
}

fn create_downsample_bind_group(device: &Device, cache: &DownsampleCache, src_view: &TextureView) -> Result<BindGroup, MipmapError> {
    let group = device.create_bind_group(&BindGroupDescriptor {
        label: Some("rune_gpu mipmap bg"),
        layout: &cache.bind_group_layout,
        entries: &[
            BindGroupEntry { binding: 0, resource: BindingResource::TextureView(src_view) },
            BindGroupEntry { binding: 1, resource: BindingResource::Sampler(&cache.sampler) },
        ],
    });
    if bind_group_is_valid(&group) { Ok(group) } else { Err(MipmapError::InvalidTexture) }
}

fn encode_downsample_pass(
    encoder: &mut CommandEncoder,
    pipeline: &RenderPipeline,
    bind_group: &BindGroup,
    dst_view: &TextureView,
) {
    let mut pass = encoder.begin_render_pass(&RenderPassDescriptor {
        label: Some("rune_gpu mipmap downsample"),
        color_attachments: &[Some(RenderPassColorAttachment {
            view: dst_view,
            depth_slice: None,
            resolve_target: None,
            ops: Operations { load: LoadOp::Clear(Color::TRANSPARENT), store: StoreOp::Store },
        })],
        ..Default::default()
    });
    pass.set_pipeline(pipeline);
    pass.set_bind_group(0, bind_group, &[]);
    pass.draw(0..3, 0..1);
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

#[cfg(all(target_vendor = "apple", feature = "metal-backend"))]
fn texture_is_valid(t: &Texture) -> bool { cfg!(feature = "test-gpu-noop") || crate::metal::texture_is_valid(t) }
#[cfg(all(any(target_os = "linux", target_os = "android"), not(feature = "test-gpu-noop")))]
fn texture_is_valid(t: &Texture) -> bool { t.raw_vulkan().is_some() }
#[cfg(all(target_os = "windows", not(feature = "test-gpu-noop")))]
fn texture_is_valid(t: &Texture) -> bool { t.raw_dx12().is_some() }
#[cfg(not(any(all(target_vendor = "apple", feature = "metal-backend"), all(any(target_os = "linux", target_os = "android", target_os = "windows"), not(feature = "test-gpu-noop")))))]
fn texture_is_valid(_t: &Texture) -> bool { true }

#[cfg(all(target_vendor = "apple", feature = "metal-backend", not(feature = "test-gpu-noop")))]
fn view_is_valid(v: &TextureView) -> bool { crate::metal::view_is_valid(v) }
#[cfg(all(target_vendor = "apple", feature = "metal-backend", not(feature = "test-gpu-noop")))]
fn bind_group_is_valid(g: &BindGroup) -> bool { crate::metal::bind_group_is_valid(g) }
#[cfg(all(any(target_os = "linux", target_os = "android", target_os = "windows"), not(feature = "test-gpu-noop")))]
fn view_is_valid(v: &TextureView) -> bool { v.raw.is_some() }
#[cfg(all(any(target_os = "linux", target_os = "android", target_os = "windows"), not(feature = "test-gpu-noop")))]
fn bind_group_is_valid(g: &BindGroup) -> bool { g.raw.is_some() }
#[cfg(not(any(all(target_vendor = "apple", feature = "metal-backend", not(feature = "test-gpu-noop")), all(any(target_os = "linux", target_os = "android", target_os = "windows"), not(feature = "test-gpu-noop")))))]
fn view_is_valid(_v: &TextureView) -> bool { true }
#[cfg(not(any(all(target_vendor = "apple", feature = "metal-backend", not(feature = "test-gpu-noop")), all(any(target_os = "linux", target_os = "android", target_os = "windows"), not(feature = "test-gpu-noop")))))]
fn bind_group_is_valid(_g: &BindGroup) -> bool { true }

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

#[cfg(test)]
mod chain_tests {
    use super::{
        DeviceKey, Features, MipmapChain, MipmapChainKey, Strategy, TextureDimension,
        TextureFormat, TextureUsages, select_strategy,
    };

    #[test]
    fn mipmap_chain_key_invalidates_on_any_field_mismatch() {
        let dev_a = DeviceKey::next();
        let dev_b = DeviceKey::next();
        let base = MipmapChainKey {
            device: dev_a,
            cache_id: 1,
            format: TextureFormat::Rgba8Unorm,
            mip_level_count: 4,
            array_layers: 2,
        };
        let same = base;
        assert_eq!(base, same);
        assert_ne!(base, MipmapChainKey { device: dev_b, ..base });
        assert_ne!(base, MipmapChainKey { cache_id: 2, ..base });
        assert_ne!(base, MipmapChainKey { format: TextureFormat::Bgra8Unorm, ..base });
        assert_ne!(base, MipmapChainKey { mip_level_count: 5, ..base });
        assert_ne!(base, MipmapChainKey { array_layers: 1, ..base });
    }

    #[test]
    fn mipmap_chain_default_is_empty_and_noop_or_metal_blit_skip_render_pass() {
        let mut chain = MipmapChain::default();
        assert!(chain.is_empty());
        chain.clear();
        assert!(chain.is_empty());
        assert_eq!(
            select_strategy(
                false,
                TextureFormat::Rgba8Unorm,
                TextureDimension::D2,
                1,
                1,
                TextureUsages::TEXTURE_BINDING,
                Features::empty(),
            ),
            Ok(None),
        );
        assert_eq!(
            select_strategy(
                true,
                TextureFormat::Rgba8Unorm,
                TextureDimension::D2,
                1,
                0,
                TextureUsages::TEXTURE_BINDING,
                Features::empty(),
            ),
            Ok(None),
        );
        assert_eq!(
            select_strategy(
                true,
                TextureFormat::Bgra8Unorm,
                TextureDimension::D2,
                1,
                8,
                TextureUsages::COPY_DST,
                Features::empty(),
            ),
            Ok(Some(Strategy::MetalBlit)),
        );
    }

    #[test]
    fn reserve_chain_storage_rejects_excessive_counts() {
        use super::{MipmapError, reserve_chain_storage};

        let (views, bgs) = reserve_chain_storage(2, 4).expect("small chain");
        assert!(views.capacity() >= 8 && bgs.capacity() >= 6);
        assert_eq!(reserve_chain_storage(u32::MAX, u32::MAX).err(), Some(MipmapError::InvalidTexture));
        assert_eq!(reserve_chain_storage(1, 0).err(), Some(MipmapError::InvalidTexture));
    }

    #[cfg(all(target_vendor = "apple", feature = "metal-backend", not(feature = "test-gpu-noop")))]
    #[test]
    fn metal_empty_bind_group_is_invalid() {
        assert!(!super::bind_group_is_valid(&super::BindGroup { raw: None }));
    }

    #[cfg(all(any(target_os = "linux", target_os = "android", target_os = "windows"), not(feature = "test-gpu-noop")))]
    #[test]
    fn generate_cached_rejects_invalid_handles_and_recovers() {
        use super::{
            BindGroup, MipmapError, MipmapGenerator, RENDER_DOWNSAMPLE_USAGES, Sampler,
            bind_group_is_valid, texture_is_valid, view_is_valid,
        };
        use crate::{
            CommandEncoderDescriptor, DeviceDescriptor, ErrorFilter, Extent3d, Instance,
            InstanceDescriptor, RequestAdapterOptions, TextureDescriptor, TextureViewDescriptor,
        };

        #[cfg(any(target_os = "linux", target_os = "android"))]
        let inv_bg = BindGroup { raw: None };
        #[cfg(target_os = "windows")]
        let inv_bg = BindGroup { raw: None, _live: None };
        #[cfg(any(target_os = "linux", target_os = "android"))]
        let inv_sampler = Sampler { raw: None };
        #[cfg(target_os = "windows")]
        let inv_sampler = Sampler { id: DeviceKey::next(), raw: None };
        assert!(!bind_group_is_valid(&inv_bg));

        crate::register_effects_spv_library();
        crate::register_effects_dxbc_library();
        let instance = Instance::new(InstanceDescriptor::new_without_display_handle());
        let Ok(adapter) = rune_core::task::block_on(instance.request_adapter(&RequestAdapterOptions::default())) else {
            return;
        };
        let Ok((device, _queue)) = rune_core::task::block_on(adapter.request_device(&DeviceDescriptor::default())) else {
            return;
        };
        let good_tex = device.create_texture(&TextureDescriptor {
            label: Some("mipmap valid"),
            size: Extent3d { width: 4, height: 4, depth_or_array_layers: 1 },
            mip_level_count: 3, sample_count: 1, dimension: TextureDimension::D2,
            format: TextureFormat::Rgba8Unorm, usage: RENDER_DOWNSAMPLE_USAGES, view_formats: &[],
        });
        assert!(texture_is_valid(&good_tex));
        let scope = device.push_error_scope(ErrorFilter::Validation);
        let inv_tex = device.create_texture(&TextureDescriptor {
            label: Some("mipmap invalid"),
            size: Extent3d { width: 0, height: 0, depth_or_array_layers: 1 },
            mip_level_count: 3, sample_count: 1, dimension: TextureDimension::D2,
            format: TextureFormat::Rgba8Unorm, usage: RENDER_DOWNSAMPLE_USAGES, view_formats: &[],
        });
        assert!(rune_core::task::block_on(scope.pop()).is_some());
        assert!(!texture_is_valid(&inv_tex));
        let inv_view = inv_tex.create_view(&TextureViewDescriptor::default());
        assert!(!view_is_valid(&inv_view));

        let mut enc = device.create_command_encoder(&CommandEncoderDescriptor::default());
        let mut chain = MipmapChain::default();
        let mut fresh = MipmapGenerator::new(&device);
        assert_eq!(fresh.generate_cached(&mut enc, &inv_tex, &mut chain), Err(MipmapError::InvalidTexture));
        assert!(fresh.cache.is_none() && chain.is_empty());
        assert_eq!(fresh.generate(&mut enc, &inv_tex), Err(MipmapError::InvalidTexture));

        // Invalid single-mip textures also fail with `InvalidTexture` instead of returning `Ok(())`.
        let scope = device.push_error_scope(ErrorFilter::Validation);
        let inv_single = device.create_texture(&TextureDescriptor {
            label: Some("mipmap invalid single"),
            size: Extent3d { width: 0, height: 0, depth_or_array_layers: 1 },
            mip_level_count: 1, sample_count: 1, dimension: TextureDimension::D2,
            format: TextureFormat::Rgba8Unorm, usage: RENDER_DOWNSAMPLE_USAGES, view_formats: &[],
        });
        assert!(rune_core::task::block_on(scope.pop()).is_some());
        assert_eq!(fresh.generate(&mut enc, &inv_single), Err(MipmapError::InvalidTexture));

        // Populate chain, fail on invalid multi-mip & single-mip textures (clears chain), then recover.
        assert_eq!(fresh.generate_cached(&mut enc, &good_tex, &mut chain), Ok(()));
        assert!(!chain.is_empty());
        assert_eq!(fresh.generate_cached(&mut enc, &inv_tex, &mut chain), Err(MipmapError::InvalidTexture));
        assert!(chain.is_empty() && fresh.cache.is_some());
        assert_eq!(fresh.generate_cached(&mut enc, &good_tex, &mut chain), Ok(()));
        assert_eq!(fresh.generate_cached(&mut enc, &inv_single, &mut chain), Err(MipmapError::InvalidTexture));
        assert!(chain.is_empty() && fresh.cache.is_some());
        assert_eq!(fresh.generate_cached(&mut enc, &good_tex, &mut chain), Ok(()));
        assert!(!chain.is_empty());

        // Simulate mid-build bind-group failure via an invalid sampler: both `chain` and
        // `DownsampleCache` clear so the next retry recovers without manual repair.
        let bad_cache_id = super::NEXT_DOWNSAMPLE_CACHE_ID.fetch_add(1, super::Ordering::Relaxed);
        {
            let cache = fresh.cache.as_mut().expect("cache");
            cache.id = bad_cache_id;
            cache.sampler = inv_sampler;
        }
        assert_eq!(fresh.generate_cached(&mut enc, &good_tex, &mut chain), Err(MipmapError::InvalidTexture));
        assert!(chain.is_empty() && fresh.cache.is_none());
        assert_eq!(fresh.generate_cached(&mut enc, &good_tex, &mut chain), Ok(()));
        assert!(!chain.is_empty() && fresh.cache.as_ref().is_some_and(|c| c.id != bad_cache_id));

        // Poisoned view or bind group inside an existing entry is rejected and rebuilt.
        let cache_id = fresh.cache.as_ref().expect("cache").id;
        chain.entry.as_deref_mut().expect("cached").views[1] = inv_view;
        assert!(!chain.matches(device.key(), cache_id, &good_tex));
        assert_eq!(fresh.generate_cached(&mut enc, &good_tex, &mut chain), Ok(()));
        assert!(view_is_valid(&chain.entry.as_deref().expect("rebuilt").views[1]));

        chain.entry.as_deref_mut().expect("cached").bind_groups[0] = inv_bg;
        assert!(!chain.matches(device.key(), cache_id, &good_tex));
        assert_eq!(fresh.generate_cached(&mut enc, &good_tex, &mut chain), Ok(()));
        assert!(bind_group_is_valid(&chain.entry.as_deref().expect("rebuilt").bind_groups[0]));
    }

    #[cfg(all(feature = "test-gpu-noop", not(target_arch = "wasm32")))]
    #[test]
    fn generate_cached_reuses_and_invalidates_chain() {
        use super::{MipmapGenerator, RENDER_DOWNSAMPLE_USAGES};
        use crate::{
            Backends, CommandEncoderDescriptor, Device, DeviceDescriptor, Extent3d, Instance,
            InstanceDescriptor, MipmapError, RequestAdapterOptions, Texture, TextureDescriptor,
        };

        fn open_noop() -> Device {
            let mut desc = InstanceDescriptor::new_without_display_handle();
            desc.backends = Backends::NOOP;
            desc.backend_options.noop.enable = true;
            let instance = Instance::new(desc);
            let adapter =
                rune_core::task::block_on(instance.request_adapter(&RequestAdapterOptions::default()))
                    .expect("noop adapter");
            let (device, _queue) =
                rune_core::task::block_on(adapter.request_device(&DeviceDescriptor::default()))
                    .expect("noop device");
            device
        }

        fn make_tex(
            device: &Device,
            mips: u32,
            layers: u32,
            format: TextureFormat,
            usage: TextureUsages,
        ) -> Texture {
            device.create_texture(&TextureDescriptor {
                label: Some("mipmap chain test"),
                size: Extent3d { width: 16, height: 16, depth_or_array_layers: layers },
                mip_level_count: mips,
                sample_count: 1,
                dimension: TextureDimension::D2,
                format,
                usage,
                view_formats: &[],
            })
        }

        let d1 = open_noop();
        let tex_a = make_tex(&d1, 4, 2, TextureFormat::Rgba8Unorm, RENDER_DOWNSAMPLE_USAGES);
        let tex_b = make_tex(&d1, 4, 2, TextureFormat::Rgba8Unorm, RENDER_DOWNSAMPLE_USAGES);
        let single = make_tex(&d1, 1, 1, TextureFormat::Rgba8Unorm, TextureUsages::TEXTURE_BINDING);
        let bad = make_tex(&d1, 4, 1, TextureFormat::Rgba8Uint, RENDER_DOWNSAMPLE_USAGES);

        let mut gen_a = MipmapGenerator::new(&d1);
        let mut chain = MipmapChain::default();
        {
            let mut enc = d1.create_command_encoder(&CommandEncoderDescriptor::default());
            assert_eq!(gen_a.generate_cached(&mut enc, &tex_a, &mut chain), Ok(()));
        }
        let (first_view, cache_id_a) = {
            let entry = chain.entry.as_deref().expect("cached chain");
            assert_eq!(entry.views.len(), 8);
            assert_eq!(entry.bind_groups.len(), 6);
            (entry.views[0].clone(), entry.key.cache_id)
        };
        #[cfg(feature = "test-gpu-counters")]
        {
            let c = d1.get_internal_counters();
            assert_eq!(c.hal.texture_views.read(), 8);
            assert_eq!(c.hal.bind_groups.read(), 6);
        }

        // Same texture and generator reuses the cached views and bind groups.
        {
            let mut enc = d1.create_command_encoder(&CommandEncoderDescriptor::default());
            assert_eq!(gen_a.generate_cached(&mut enc, &tex_a, &mut chain), Ok(()));
        }
        assert_eq!(chain.entry.as_deref().expect("cached").views[0], first_view);

        // Distinct texture with identical shape/format invalidates and rebuilds.
        {
            let mut enc = d1.create_command_encoder(&CommandEncoderDescriptor::default());
            assert_eq!(gen_a.generate_cached(&mut enc, &tex_b, &mut chain), Ok(()));
        }
        let second_view = chain.entry.as_deref().expect("rebuilt").views[0].clone();
        assert_ne!(second_view, first_view);
        assert_eq!(second_view.texture(), &tex_b);

        // New generator on the same device has a distinct downsample cache id and rebuilds.
        let mut gen_b = MipmapGenerator::new(&d1);
        {
            let mut enc = d1.create_command_encoder(&CommandEncoderDescriptor::default());
            assert_eq!(gen_b.generate_cached(&mut enc, &tex_b, &mut chain), Ok(()));
        }
        let entry_b = chain.entry.as_deref().expect("rebuilt for new cache");
        assert_ne!(entry_b.key.cache_id, cache_id_a);
        assert_ne!(entry_b.views[0], second_view);

        // Distinct device invalidates and rebuilds.
        let d2 = open_noop();
        let tex_d2 = make_tex(&d2, 2, 1, TextureFormat::Rgba8Unorm, RENDER_DOWNSAMPLE_USAGES);
        let mut gen_d2 = MipmapGenerator::new(&d2);
        {
            let mut enc = d2.create_command_encoder(&CommandEncoderDescriptor::default());
            assert_eq!(gen_d2.generate_cached(&mut enc, &tex_d2, &mut chain), Ok(()));
        }
        let entry_d2 = chain.entry.as_deref().expect("rebuilt for new device");
        assert_eq!(entry_d2.key.device, d2.key());
        assert_ne!(entry_d2.key.device, d1.key());
        assert_eq!(entry_d2.views.len(), 2);
        assert_eq!(entry_d2.bind_groups.len(), 1);

        // Single-mip textures and unsupported formats clear the cached chain.
        {
            let mut enc = d1.create_command_encoder(&CommandEncoderDescriptor::default());
            assert_eq!(gen_a.generate_cached(&mut enc, &single, &mut chain), Ok(()));
            assert!(chain.is_empty());
            assert_eq!(gen_a.generate_cached(&mut enc, &tex_a, &mut chain), Ok(()));
            assert!(!chain.is_empty());
            assert_eq!(
                gen_a.generate_cached(&mut enc, &bad, &mut chain),
                Err(MipmapError::UnsupportedFormat(TextureFormat::Rgba8Uint)),
            );
            assert_eq!(gen_a.generate(&mut enc, &tex_a), Ok(()));
        }
        assert!(chain.is_empty());
        // Reservation failure leaves `DownsampleCache` uninitialized and chain empty.
        let huge = make_tex(&d1, u32::MAX, u32::MAX, TextureFormat::Rgba8Unorm, RENDER_DOWNSAMPLE_USAGES);
        let mut fresh = MipmapGenerator::new(&d1);
        {
            let mut enc = d1.create_command_encoder(&CommandEncoderDescriptor::default());
            assert_eq!(fresh.generate_cached(&mut enc, &huge, &mut chain), Err(MipmapError::InvalidTexture));
        }
        assert!(fresh.cache.is_none() && fresh.cached_pipeline_count() == 0 && chain.is_empty());
        drop((first_view, second_view));
        #[cfg(feature = "test-gpu-counters")]
        {
            let c = d1.get_internal_counters();
            assert_eq!(c.hal.texture_views.read(), 0);
            assert_eq!(c.hal.bind_groups.read(), 0);
        }
    }
}
