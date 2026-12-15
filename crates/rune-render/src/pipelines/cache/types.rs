//! Key and cached-bundle types for [`super::DevicePipelineCache`].

use crate::{Blend, dxbc, variant};

/// Upper bound on format-keyed pipeline entries retained per built-in pipeline family on a single
/// device. Real apps use 1-4 surface/layer formats; this bounds cache growth if exotic formats
/// are cycled on one device.
pub const MAX_PIPELINES_PER_FAMILY: usize = 16;

/// Stable identity of a live `wgpu::Device`, distinct across separate `wgpu::Instance`s (unlike
/// `wgpu::Device`'s `PartialEq`/`Hash`, which compares per-instance `DeviceId`s on `wgpu-core`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DeviceId {
    #[cfg(not(target_arch = "wasm32"))]
    Hal(usize),
    #[cfg(all(target_arch = "wasm32", feature = "webgl"))]
    Hal(usize),
    #[cfg(all(target_vendor = "apple", feature = "metal-backend"))]
    NativeMetal(usize),
    #[cfg(target_arch = "wasm32")]
    WebGpu(u64),
}

impl DeviceId {
    /// Extracts a unique identity for `device` without retaining any handle to it, or `None` if
    /// the backend cannot be identified safely.
    #[allow(unsafe_code)]
    pub fn of(device: &rune_gpu::Device) -> Option<Self> {
        #[cfg(all(target_vendor = "apple", feature = "metal-backend"))]
        if let Some(ptr) = rune_gpu::metal::device_identity(device) {
            return Some(Self::NativeMetal(ptr));
        }
        #[cfg(target_os = "windows")]
        // SAFETY: borrows the HAL device only to read its heap address as an identity key.
        if let Some(hal) = unsafe { device.as_hal::<rune_gpu::hal::api::Dx12>() } {
            return Some(Self::Hal(std::ptr::from_ref(&*hal).addr()));
        }
        #[cfg(all(target_vendor = "apple", feature = "wgpu-metal-fallback"))]
        // SAFETY: borrows the HAL device only to read its heap address as an identity key.
        if let Some(hal) = unsafe { device.as_hal::<rune_gpu::hal::api::Metal>() } {
            return Some(Self::Hal(std::ptr::from_ref(&*hal).addr()));
        }
        #[cfg(all(not(target_vendor = "apple"), not(target_arch = "wasm32"), not(target_os = "windows")))]
        // SAFETY: borrows the HAL device only to read its heap address as an identity key.
        if let Some(hal) = unsafe { device.as_hal::<rune_gpu::hal::api::Vulkan>() } {
            return Some(Self::Hal(std::ptr::from_ref(&*hal).addr()));
        }
        #[cfg(any(target_os = "android", all(target_os = "linux", feature = "gles"), all(target_arch = "wasm32", feature = "webgl")))]
        // SAFETY: borrows the HAL device only to read its heap address as an identity key.
        if let Some(hal) = unsafe { device.as_hal::<rune_gpu::hal::api::Gles>() } {
            return Some(Self::Hal(std::ptr::from_ref(&*hal).addr()));
        }
        #[cfg(feature = "test-gpu-noop")]
        // SAFETY: borrows the HAL device only to read its heap address as an identity key.
        if let Some(hal) = unsafe { device.as_hal::<rune_gpu::hal::api::Noop>() } {
            return Some(Self::Hal(std::ptr::from_ref(&*hal).addr()));
        }
        #[cfg(target_arch = "wasm32")]
        if device.as_webgpu().is_some() {
            return Some(Self::WebGpu(webgpu_device_id(device)));
        }
        #[cfg(target_arch = "wasm32")]
        {
            None
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let _ = device;
            None
        }
    }
}

/// Extracts `WebDevice`'s process-unique `wgpu::cmp::Identifier` (`NonZeroU64`) via its `Hash`
/// implementation (`DispatchDevice` discriminant + `WebDevice::ident`).
#[cfg(target_arch = "wasm32")]
fn webgpu_device_id(device: &rune_gpu::Device) -> u64 {
    use std::hash::{Hash, Hasher};
    struct CaptureU64(u64);
    impl Hasher for CaptureU64 {
        fn finish(&self) -> u64 { self.0 }
        fn write(&mut self, bytes: &[u8]) {
            for &b in bytes {
                self.0 = self.0.wrapping_mul(0x100000001b3) ^ u64::from(b);
            }
        }
        fn write_u64(&mut self, i: u64) { self.0 = i; }
    }
    let mut h = CaptureU64(0xcbf29ce484222325);
    device.hash(&mut h);
    h.finish()
}

/// Which built-in uber shader variant a renderer uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum UberKey {
    /// Classic `shader.wgsl` (`vs`, 4 bind-group entries).
    Classic { precompiled: bool },
    /// Windfoil `shader.wgsl` + `outline.wgsl` (`vs`, 5 bind-group entries).
    Windfoil { precompiled: bool },
}

/// Whether Windfoil precompiled bytecode is enabled for the current thread/process.
pub fn windfoil_precompiled() -> bool {
    #[cfg(target_os = "windows")]
    { crate::dxbc::enabled() }
    #[cfg(target_os = "macos")]
    { crate::metallib::metallib_enabled() }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    { false }
}

/// Whether Classic precompiled bytecode is enabled for the current thread/process.
pub fn classic_precompiled() -> bool {
    #[cfg(target_os = "macos")]
    { crate::metallib::metallib_enabled() }
    #[cfg(not(target_os = "macos"))]
    { false }
}

/// Whether DXBC precompiled pass shaders (`surface_alpha`, `layer_blur`, `backdrop_blur`) are
/// enabled on this target.
pub fn pass_precompiled() -> bool {
    #[cfg(target_os = "windows")]
    { crate::dxbc::enabled() }
    #[cfg(not(target_os = "windows"))]
    { false }
}

/// True in tests that force precompiled DXBC off (`dxbc::with_dxbc_enabled(false, ...)`) so
/// Naga HLSL freshness checks always compile WGSL fresh and emit logs.
pub fn bypass_for_test() -> bool {
    #[cfg(all(any(test, feature = "test-hooks"), target_os = "windows"))]
    { crate::dxbc::is_forced_off() }
    #[cfg(not(all(any(test, feature = "test-hooks"), target_os = "windows")))]
    { false }
}

#[cfg(any(target_arch = "wasm32", any(test, feature = "test-hooks")))]
std::thread_local! {
    static BYPASS_DEPTH: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

pub(super) fn is_bypassed() -> bool {
    #[cfg(any(target_arch = "wasm32", any(test, feature = "test-hooks")))]
    { BYPASS_DEPTH.with(|d| d.get() > 0) }
    #[cfg(not(any(target_arch = "wasm32", any(test, feature = "test-hooks"))))]
    { false }
}

/// Runs `f` with the per-device pipeline cache bypassed on the current thread so throwaway,
/// diverted, or link-deferred renderers (such as WebGPU async pipeline warming and WebGL2
/// deferred `KHR_parallel_shader_compile` linking in `platform::web::pipelines`) neither read
/// from nor populate the shared device cache.
#[cfg(any(target_arch = "wasm32", any(test, feature = "test-hooks")))]
pub fn without_cache<R>(f: impl FnOnce() -> R) -> R {
    struct Restore(usize);
    impl Drop for Restore {
        fn drop(&mut self) {
            BYPASS_DEPTH.with(|d| d.set(self.0));
        }
    }
    let prev = BYPASS_DEPTH.with(|d| {
        let prev = d.get();
        d.set(prev + 1);
        prev
    });
    let _restore = Restore(prev);
    f()
}

/// Immutable uber shader layouts and modules cached per `(DeviceId, UberKey)`.
#[derive(Clone)]
pub struct CachedUber {
    pub bind_layout: rune_gpu::BindGroupLayout,
    pub layout: rune_gpu::PipelineLayout,
    pub shader: Option<dxbc::Shaders>,
    pub source: variant::Source,
}

/// Key for a cached uber `RenderPipeline` (main pass, `extra` formats, isolated layer target,
/// layer composite, or `Blend::PlusLighter`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UberPipelineKey {
    pub uber: UberKey,
    pub format: rune_gpu::TextureFormat,
    pub vertex_entry: &'static str,
    pub blend: Blend,
}

/// Key for a cached dual-source subpixel LCD `RenderPipeline` bundle.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct LcdPipelineKey {
    pub uber: UberKey,
    pub format: rune_gpu::TextureFormat,
    pub vertex_entry: &'static str,
    pub precompiled: bool,
}

/// Cached dual-source subpixel LCD pipelines for one [`LcdPipelineKey`]: `uber` handles
/// outline RGB/BGR glyphs and unsplit mixed spans; `atlas` handles outline-free ClearType /
/// Windfoil `lcd_mask` atlas runs (`glyph_lcd_atlas.wgsl`).
#[derive(Clone)]
pub struct CachedLcdPipelines {
    pub uber: rune_gpu::RenderPipeline,
    pub atlas: Option<rune_gpu::RenderPipeline>,
}

/// Immutable down/up pipelines, bind-group layouts, and sampler for [`crate::backdrop_blur`].
#[derive(Clone)]
pub struct BackdropBlurBase {
    pub down: rune_gpu::RenderPipeline,
    pub up: rune_gpu::RenderPipeline,
    pub level_layout: rune_gpu::BindGroupLayout,
    pub result_layout: rune_gpu::BindGroupLayout,
    pub sampler: rune_gpu::Sampler,
}

/// Immutable composite pipeline layout and shader stages for [`crate::backdrop_blur`].
#[derive(Clone)]
pub struct BackdropCompositeBase {
    pub composite_layout: rune_gpu::PipelineLayout,
    pub composite: Option<dxbc::Shaders>,
    #[cfg_attr(not(target_os = "windows"), allow(dead_code))]
    pub composite_precompiled: bool,
}

/// Composite render pipelines for [`crate::backdrop_blur`] on one target format.
#[derive(Clone)]
pub struct BackdropCompositePipelines {
    /// Single-pass `SourceOver` composite for targets whose pixels are guaranteed opaque (`a == 1`).
    pub source_over: rune_gpu::RenderPipeline,
    /// Pass 1 for translucent targets: scales destination RGBA by `1 - cov` using a 1x1 white mask.
    pub erase: rune_gpu::RenderPipeline,
    /// Pass 2 for translucent targets: adds premultiplied `col * cov` onto the attenuated target.
    pub add: rune_gpu::RenderPipeline,
}

/// Immutable bind-group layout, pipeline layout, and shader stages for filtered backdrop
/// compositing (`backdrop_blur::filter`).
#[derive(Clone)]
pub struct BackdropFilterBase {
    pub bind_layout: rune_gpu::BindGroupLayout,
    pub pipeline_layout: rune_gpu::PipelineLayout,
    pub shaders: Option<dxbc::Shaders>,
    #[cfg_attr(not(target_os = "windows"), allow(dead_code))]
    pub shaders_precompiled: bool,
}

/// Format-specialized `SourceOver` and `Add` pipelines for filtered backdrop compositing.
#[derive(Clone)]
pub struct BackdropFilterPipelines {
    pub source_over: rune_gpu::RenderPipeline,
    pub add: rune_gpu::RenderPipeline,
}

/// Immutable bind-group layout, pipeline layout, and shader for `damaged::Blit`.
#[derive(Clone)]
pub struct DamageBlitBase {
    pub layout: rune_gpu::BindGroupLayout,
    pub pipeline_layout: rune_gpu::PipelineLayout,
    pub module: Option<dxbc::TrackedShader>,
}

/// Immutable bind-group layout, pipeline layout, and shader for `pass::blit::BackdropBlit`.
#[derive(Clone)]
pub struct BackdropBlitBase {
    pub layout: rune_gpu::BindGroupLayout,
    pub pipeline_layout: rune_gpu::PipelineLayout,
    pub module: Option<dxbc::TrackedShader>,
}

/// Immutable pipeline layout and shader for `damaged::Clear`.
#[derive(Clone)]
pub struct DamageClearBase {
    pub pipeline_layout: rune_gpu::PipelineLayout,
    pub module: Option<dxbc::TrackedShader>,
}

/// Immutable bind-group layout, pipeline layout, and shaders for `surface_alpha::AlphaSurface`.
#[derive(Clone)]
pub struct SurfaceAlphaBase {
    pub layout: rune_gpu::BindGroupLayout,
    pub pipeline_layout: rune_gpu::PipelineLayout,
    pub shaders: Option<dxbc::Shaders>,
}

/// Key for a cached custom `El::shader` `RenderPipeline` (`ShaderSpec::content_hash`, target
/// `TextureFormat`).
///
/// All other pipeline descriptor fields (`ElementShaderBase` layouts, `rune_vs_main` vertex entry,
/// default primitive/multisample state, `blend: None`, `ColorWrites::ALL`, `depth_stencil: None`)
/// are invariant across custom element shaders; the fragment entry point is hashed into
/// `content_hash`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ElementShaderPipelineKey {
    pub content_hash: u64,
    pub format: rune_gpu::TextureFormat,
}

/// Immutable bind-group layout, pipeline layout, sampler, and 1x1 transparent stand-in texture view
/// for custom `El::shader` passes.
#[derive(Clone)]
pub struct ElementShaderBase {
    pub bind_layout: rune_gpu::BindGroupLayout,
    pub pipeline_layout: rune_gpu::PipelineLayout,
    pub sampler: rune_gpu::Sampler,
    pub _empty_texture: std::sync::Arc<rune_staging::OwnedTexture>,
    pub empty_view: rune_gpu::TextureView,
}

/// Immutable style bind-group layout, pipeline layout, and shader module for the 24 B compact
/// gray-glyph pipeline (`glyph_compact.wgsl`), keyed per [`UberKey`] because group 0 shares
/// the uber bind layout (5 entries on Classic, 6 on Windfoil).
#[derive(Clone)]
pub struct CompactGlyphBase {
    pub style_bgl: rune_gpu::BindGroupLayout,
    pub pipeline_layout: rune_gpu::PipelineLayout,
    pub shaders: Option<dxbc::Shaders>,
    pub shaders_precompiled: bool,
    pub unfaded_shaders: Option<dxbc::Shaders>,
    pub unfaded_shaders_precompiled: bool,
    pub lcd_shaders: Option<dxbc::Shaders>,
    pub lcd_shaders_precompiled: bool,
    pub lcd_unfaded_shaders: Option<dxbc::Shaders>,
    pub lcd_unfaded_shaders_precompiled: bool,
    pub lcd_gray_shaders: Option<dxbc::Shaders>,
    pub lcd_gray_shaders_precompiled: bool,
}

/// Maps a render pipeline descriptor label to a stable `'static` key for `PipelineBuildEvent`.
pub(crate) fn pipeline_label_key(label: Option<&str>) -> &'static str {
    match label {
        Some("uber") => "uber",
        Some("subpixel uber") => "subpixel uber",
        Some("pinned uber") => "pinned uber",
        Some("element shader") => "element shader",
        Some("layer gaussian") => "layer gaussian",
        Some("layer gaussian axis") => "layer gaussian axis",
        Some("backdrop blur") => "backdrop blur",
        Some("backdrop blur composite") => "backdrop blur composite",
        Some("backdrop blur filter") => "backdrop blur filter",
        Some("backdrop blur filter composite") => "backdrop blur filter composite",
        Some("backdrop blit") => "backdrop blit",
        Some("damage blit") => "damage blit",
        Some("damage clear") => "damage clear",
        Some("damage clear transparent") => "damage clear transparent",
        Some("glyph lcd atlas") => "glyph lcd atlas",
        Some("compact glyph") => "compact glyph",
        Some("compact glyph unfaded") => "compact glyph unfaded",
        Some("compact LCD glyph") => "compact LCD glyph",
        Some("compact LCD glyph unfaded") => "compact LCD glyph unfaded",
        Some("compact LCD glyph gray fallback") => "compact LCD glyph gray fallback",
        Some("rounded corners") => "rounded corners",
        Some("atlas fill") => "atlas fill",
        Some("affine layer composite") => "affine layer composite",
        Some("linear mask layer composite") => "linear mask layer composite",
        Some("inline cutout leaf") => "inline cutout leaf",
        Some("motion blur layer composite") => "motion blur layer composite",
        Some("scroll fade blur pass1") => "scroll fade blur pass1",
        Some("scroll fade blur composite") => "scroll fade blur composite",
        Some("drop shadow alpha blur") => "drop shadow alpha blur",
        Some("drop shadow composite") => "drop shadow composite",
        Some("blur atlas pass") => "blur atlas pass",
        Some("blur atlas composite") => "blur atlas composite",
        Some("alpha conversion") => "alpha conversion",
        Some("straight alpha") => "straight alpha",
        Some("premultiplied composition") => "premultiplied composition",
        Some("scaled backdrop crop composite") => "scaled backdrop crop composite",
        _ => "render pipeline",
    }
}

/// Maps a `wgpu::TextureFormat` to a zero-allocation `'static` name for `LayerTargetAllocEvent`.
pub(crate) fn texture_format_name(format: rune_gpu::TextureFormat) -> &'static str {
    match format {
        rune_gpu::TextureFormat::Bgra8Unorm => "Bgra8Unorm",
        rune_gpu::TextureFormat::Bgra8UnormSrgb => "Bgra8UnormSrgb",
        rune_gpu::TextureFormat::Rgba8Unorm => "Rgba8Unorm",
        rune_gpu::TextureFormat::Rgba8UnormSrgb => "Rgba8UnormSrgb",
        rune_gpu::TextureFormat::Rgba16Float => "Rgba16Float",
        rune_gpu::TextureFormat::Rgb10a2Unorm => "Rgb10a2Unorm",
        rune_gpu::TextureFormat::Rgba8Snorm => "Rgba8Snorm",
        rune_gpu::TextureFormat::R8Unorm => "R8Unorm",
        _ => "Other",
    }
}
