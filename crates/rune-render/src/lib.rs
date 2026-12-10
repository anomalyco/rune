//! Window-free instanced `wgpu` renderer, offscreen layer compositor, partial-damage tracker,
//! built-in shaders/pipelines, and GPU residency accounting for Rune.

use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use rune_core::{Blend, BlendMode};
pub(crate) use rune_image::pixels::ImageAtlas;
pub(crate) use rune_text::{ATLAS_SIZE, Atlas};

#[doc(hidden)]
pub mod backdrop_blur;
#[doc(hidden)]
pub mod breaker;
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)]
pub mod csd_corners;
#[doc(hidden)]
pub mod damaged;
#[doc(hidden)]
pub mod draw;
#[doc(hidden)]
pub mod dxbc;
#[doc(hidden)]
pub mod effect_warm;
#[doc(hidden)]
pub mod element_shader;
#[doc(hidden)]
pub mod fill;
#[doc(hidden)]
pub mod first_use;
#[doc(hidden)]
pub mod host;
#[doc(hidden)]
pub mod instance;
#[doc(hidden)]
pub mod layer_blur;
#[doc(hidden)]
pub mod layers;
#[doc(hidden)]
pub mod metallib;
#[doc(hidden)]
pub mod offscreen;
#[doc(hidden)]
pub mod outlines;
#[doc(hidden)]
pub mod pass;
#[doc(hidden)]
pub mod pipelines;
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)]
pub mod pixel_check;
#[doc(hidden)]
pub mod pose;
#[doc(hidden)]
pub mod renderer_kind;
pub mod residency;
#[doc(hidden)]
pub mod scaled;
#[doc(hidden)]
pub mod shader_check;
#[doc(hidden)]
pub mod surface_alpha;
#[doc(hidden)]
pub mod uber_wgsl;
#[doc(hidden)]
pub mod upload;
#[doc(hidden)]
pub mod variant;
#[doc(hidden)]
pub mod warm;
#[cfg(test)]
mod wgsl_minify;
#[cfg(target_os = "macos")]
#[doc(hidden)]
pub mod windfoil_metallib;

#[cfg(all(test, not(target_arch = "wasm32")))]
mod webgl_shader_tests;

use draw::RunKind;
use pass::{ActivePass, Backdrop};

pub use Renderer as RendererCore;
pub use backdrop_blur::{BACKDROP_FILTER_PARAM, BackdropCompositeUniform, BackdropFilterDraw, MAX_BACKDROP_BLURS};
pub use damaged::KeptDraw;
pub use damaged::MAX_RECTS;
#[cfg(not(target_arch = "wasm32"))]
pub use damaged::restore_via_copy as damage_restore_via_copy;
pub use damaged::supports_clear;
pub use draw::{
    COMPACT_GLYPH_BYTES, COMPACT_GLYPH_VERTEX_ATTRS, COMPACT_MAX_STYLES,
    COMPACT_STYLE_BLOCK_BYTES, COMPACT_STYLE_ENTRY_BYTES, CompactGlyphInstance, CompactGlyphRun,
    CompactGlyphStyle, GLYPH_PACK_SAVED_BYTES_PER_GLYPH, GlyphPackReasonBucket,
    GlyphPackRejectReasons, GlyphPackStats, LogicalGlyphStats, MIN_COMPACT_GLYPH_RUN,
    WIDE_INSTANCE_BYTES, classify_logical_instances,
};
pub use effect_warm::PrewarmEffects;
pub use element_shader::{
    ELEMENT_SHADER_PRELUDE_WGSL, ElementShaderDraw, LAYER_SHADER_PARAM, MAX_SHADER_UNIFORM_BYTES,
    MAX_SHADER_UNIFORM_FLOATS, ShaderSpec,
};
#[doc(hidden)]
pub use fill::FillDrift;
pub use first_use::{builtin_wgsl_hash, make_layer_blur, make_straight_alpha, precompiled_misses};
pub use host::{DeviceKey, HostDeviceHooks};
#[cfg(not(target_arch = "wasm32"))]
pub use host::{NativeHostServices, register_native_host_services};
#[cfg(target_arch = "wasm32")]
pub use host::{WebHostServices, WebScopes, register_web_host_services};
pub use instance::{
    ClipCurve, Globals, INSTANCE_WORDS, Instance, KIND_BACKDROP_BLUR, KIND_DASHED, KIND_EFFECT,
    KIND_GLYPH, KIND_GRADIENT, KIND_IMAGE, KIND_INSET, KIND_LAYER, KIND_LAYER_END, KIND_RADIAL,
    KIND_RECT, KIND_SEGMENT, KIND_SHADOW, KIND_TRIANGLE, Kind, LayerSpec, LayerTransform, NO_CLIP,
    STOP_FADE_BIAS, affine_bounds, effect_mark, end_layer, f16_bits_to_f32, homography_bounds_f64,
    homography_jacobian_2x2, invert_affine_2x3, invert_homography_3x3, mul_homography_3x3,
    pack_clip_radii, pack_fade, pack_u64_f32, perspective_approx_affine, perspective_bounds,
    shader_consts, unpack_clip_radii, unpack_fade, unpack_u64_f32, unturn_point_2x3,
    unturn_point_3x3, word,
};
#[cfg(any(test, feature = "test-hooks"))]
pub use instance::{LAYER_AFFINE_PARAM, LAYER_PERSPECTIVE_PARAM, translate_homography_3x3};
#[cfg(any(target_os = "windows", test, feature = "test-hooks"))]
pub use layers::isolated_surfaces;
pub use layers::mask::{LAYER_MASK_PARAM, LayerMaskDraw, MAX_MASK_STOPS};
pub use layers::motion_blur::{
    LAYER_MOTION_BLUR_PARAM, LayerMotionBlurDraw, MAX_MOTION_BLUR_RADIUS,
};
pub use layers::scroll_fade_blur::{
    LAYER_SCROLL_FADE_BLUR_PARAM, LayerScrollFadeBlurDraw, MIN_SCROLL_FADE_BLUR_PX,
    ScrollFadeBlurEdge, ScrollFadeExemptRange,
};
pub use layers::{LayerStats, MAX_CACHE_DIM, can_tile_cache_bounds, tiled_cache_resident};
pub use offscreen::{OFFSCREEN_FORMAT, OFFSCREEN_FORMAT_LINEAR, Offscreen};
pub use pass::blit::should_prefer_blit as should_prefer_backdrop_blit;
#[cfg(target_arch = "wasm32")]
pub use pipelines::cache::evict_by_id;
#[cfg(any(target_os = "android", target_os = "linux"))]
pub use pipelines::cache::flush_pipeline_cache_async;
#[cfg(any(target_arch = "wasm32", test, feature = "test-hooks"))]
pub use pipelines::cache::without_cache as without_pipeline_cache;
pub use pipelines::cache::{
    DeviceId, DevicePipelineGuard, WeakCache, note_pipeline_compiled, wgpu_pipeline_cache,
};
#[cfg(target_os = "android")]
pub use pipelines::vulkan_cache::{
    set_android_vulkan_cache_dir, validate_cache_dir as validate_vulkan_cache_dir,
};
pub use pipelines::{choose_pipeline_cache, pipeline_cache_enabled};
pub use renderer_kind::RendererKind;
pub use residency::{
    GpuResourceBytes, GpuResourceClass, GpuResourceKind, GpuResourceUsage, LedgerSummary,
    MemoryDomain, OwnerResidency, ResidencyLedger, ResourceOwner, SharedAllocation,
    SharedHandleKey, WindowResidency, mip_chain_bytes, residency_ledger_snapshot,
    residency_tracking_enabled, set_residency_tracking, texture_logical_bytes,
    window_residency_snapshot,
};
pub use scaled::{EffectSlot, ScaledPaint, ScaledPaintParts, SubtreeCapture, effect_slots_in};
pub use shader_check::{ShaderError, ShaderErrorKind};
#[cfg(any(target_os = "android", target_os = "linux"))]
pub use uber_wgsl::vulkan_shader_fingerprint;
#[doc(hidden)]
pub use upload::UploadPrefixProof;
pub use upload::{
    UploadPrefixRejectReasons, UploadPrefixStats, is_unit_aligned_image,
    occluder_opaque_box_max_area,
};
pub use warm::WarmRenderer;

#[cfg(not(target_arch = "wasm32"))]
#[inline]
pub fn backdrop_blur_visible(instance: &Instance, viewport: (u32, u32)) -> bool {
    backdrop_blur::plan_region(instance, viewport).is_some()
}

/// Rows the first glyph atlas page's texture starts with: a window that shows a few labels holds
/// 512 KiB of it, not 4 MiB. It doubles as its shelves fill, up to `ATLAS_SIZE` (`prepare`).
pub const ATLAS_START_ROWS: u32 = 256;

/// `RUNE_LOOP_CHECK=2` found a picture that differed from the whole frame's (`pixel_check`), so
/// the process's exit code is 3.
#[cfg(not(target_arch = "wasm32"))]
pub fn loop_pixel_check_failed() -> bool {
    pixel_check::failed()
}

/// The kinds the frame pass has a pipeline of its own for (`regen_dxbc` compiles each).
#[doc(hidden)]
pub const PINNED_KINDS: [u32; 3] = variant::PINNED;
#[doc(hidden)]
pub const DXBC_PINNED_KINDS: &[u32] = &variant::DXBC_PINNED_KINDS;

/// BLAKE3 of the WGSL the frame pass's pipeline pinned to `kind` compiles from
/// (`variant::pinned_wgsl`, `\r\n` read as `\n`).
#[doc(hidden)]
pub fn pinned_wgsl_blake3(kind: u32) -> Option<String> {
    variant::pinned_wgsl(kind).map(|wgsl| {
        // `wgsl` is owned: copy it only when it has a `\r` to normalize, else hash it as it is.
        let lf = if wgsl.contains('\r') { wgsl.replace("\r\n", "\n") } else { wgsl };
        blake3::hash(lf.as_bytes()).to_hex().to_string()
    })
}

const PREMUL_ALPHA_OVER: wgpu::BlendComponent = wgpu::BlendComponent {
    src_factor: wgpu::BlendFactor::One,
    dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha,
    operation: wgpu::BlendOperation::Add,
};

/// Fixed-function [`wgpu::BlendState`] preset for a premultiplied [`BlendMode`].
pub fn blend_mode_state(mode: BlendMode) -> wgpu::BlendState {
    match mode {
        BlendMode::Normal => wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING,
        BlendMode::PlusLighter => {
            let add = wgpu::BlendComponent {
                src_factor: wgpu::BlendFactor::One,
                dst_factor: wgpu::BlendFactor::One,
                operation: wgpu::BlendOperation::Add,
            };
            wgpu::BlendState {
                color: add,
                alpha: add,
            }
        }
        BlendMode::Multiply => wgpu::BlendState {
            color: wgpu::BlendComponent {
                src_factor: wgpu::BlendFactor::Dst,
                dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha,
                operation: wgpu::BlendOperation::Add,
            },
            alpha: PREMUL_ALPHA_OVER,
        },
        BlendMode::Screen => wgpu::BlendState {
            color: wgpu::BlendComponent {
                src_factor: wgpu::BlendFactor::One,
                dst_factor: wgpu::BlendFactor::OneMinusSrc,
                operation: wgpu::BlendOperation::Add,
            },
            alpha: PREMUL_ALPHA_OVER,
        },
        BlendMode::Darken => wgpu::BlendState {
            color: wgpu::BlendComponent {
                src_factor: wgpu::BlendFactor::One,
                dst_factor: wgpu::BlendFactor::One,
                operation: wgpu::BlendOperation::Min,
            },
            alpha: PREMUL_ALPHA_OVER,
        },
        BlendMode::Lighten => wgpu::BlendState {
            color: wgpu::BlendComponent {
                src_factor: wgpu::BlendFactor::One,
                dst_factor: wgpu::BlendFactor::One,
                operation: wgpu::BlendOperation::Max,
            },
            alpha: PREMUL_ALPHA_OVER,
        },
        BlendMode::DstOver => {
            let c = wgpu::BlendComponent {
                src_factor: wgpu::BlendFactor::OneMinusDstAlpha,
                dst_factor: wgpu::BlendFactor::One,
                operation: wgpu::BlendOperation::Add,
            };
            wgpu::BlendState { color: c, alpha: c }
        }
        BlendMode::SrcAtop => wgpu::BlendState {
            color: wgpu::BlendComponent {
                src_factor: wgpu::BlendFactor::DstAlpha,
                dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha,
                operation: wgpu::BlendOperation::Add,
            },
            alpha: wgpu::BlendComponent {
                src_factor: wgpu::BlendFactor::Zero,
                dst_factor: wgpu::BlendFactor::One,
                operation: wgpu::BlendOperation::Add,
            },
        },
        BlendMode::DstOut => {
            let c = wgpu::BlendComponent {
                src_factor: wgpu::BlendFactor::Zero,
                dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha,
                operation: wgpu::BlendOperation::Add,
            };
            wgpu::BlendState { color: c, alpha: c }
        }
        BlendMode::Xor => {
            let c = wgpu::BlendComponent {
                src_factor: wgpu::BlendFactor::OneMinusDstAlpha,
                dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha,
                operation: wgpu::BlendOperation::Add,
            };
            wgpu::BlendState { color: c, alpha: c }
        }
    }
}

pub fn blend_state(blend: Blend) -> wgpu::BlendState {
    blend_mode_state(BlendMode::from(blend))
}

/// WGSL for clipping like Rune does: `sd_rounded`, `sd_slanted`, `ramp` and
/// `clip_alpha(p, clip, fade)`.
pub const CLIP_WGSL: &str = uber_wgsl::CLIP;

/// The WGSL the precompiled DX12 bytecode is compiled from (Windfoil's, CRLF read as LF), its
/// BLAKE3 and the hash of its pipeline layout.
#[cfg(target_os = "windows")]
#[doc(hidden)]
pub fn uber_shader_identity() -> (&'static str, &'static str, u64) {
    (
        variant::windfoil_wgsl(),
        uber_wgsl::WINDFOIL_BLAKE3,
        variant::windfoil_abi_hash(),
    )
}

/// Where a compositor is asked to draw an effect slot (`Renderer::draw_range_with`).
pub struct EffectSite<'a> {
    pub index: u32,
    pub instance: &'a Instance,
    pub mark: u32,
    pub data: [f32; 4],
    pub scale: f32,
    pub opacity: f32,
    pub slant: f32,
    pub format: wgpu::TextureFormat,
    pub origin: [f32; 2],
    pub size: [u32; 2],
    pub scissor: [u32; 4],
    pub in_layer: bool,
    pub srgb_blend: bool,
    pub backdrop: Option<&'a wgpu::TextureView>,
    pub fade_stops: [f32; 2],
}

/// Called at each effect slot inside an open render pass.
pub type EffectHook<'h> = dyn FnMut(&mut wgpu::RenderPass<'_>, &EffectSite<'_>) + 'h;

/// Phase of an effect slot callback in `Renderer::draw_with_backdrop`,
/// `Renderer::encode_layers_with_backdrop`, and `Renderer::draw_target_range_with`.
pub enum EffectPhase<'a, 'p> {
    Backdrop(&'a mut wgpu::CommandEncoder),
    Draw(&'a mut wgpu::RenderPass<'p>),
}

/// Called at each effect slot across backdrop-copy and draw phases.
pub type EffectBackdropHook<'h> = dyn FnMut(EffectPhase<'_, '_>, &EffectSite<'_>) + 'h;

#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BatchBind {
    Image(usize),
    Glyph(usize),
}

macro_rules! def_renderer {
    ($vis:vis) => {
        pub struct Renderer {
            $vis effect_warm: effect_warm::EffectWarm,
            $vis pinned_building: variant::PinnedState,
            $vis element_shader_worker: element_shader::CompileWorker,
            $vis first_frame_submitted: AtomicBool,
            $vis surfaces: Option<rune_media::native_surface::SurfaceRenderer>,
            $vis surface_importer: Option<rune_media::native_surface::SurfaceImporter>,
            $vis surfaces_building: Option<rune_media::native_surface::Building>,
            $vis pipeline: wgpu::RenderPipeline,
            $vis format: wgpu::TextureFormat,
            $vis shader: Option<dxbc::Shaders>,
            $vis layout: wgpu::PipelineLayout,
            $vis vertex_entry: &'static str,
            $vis uber_key: pipelines::cache::UberKey,
            #[cfg(not(target_arch = "wasm32"))]
            $vis pipeline_cache: Option<pipelines::cache::WeakCache>,
            $vis extra: Vec<(wgpu::TextureFormat, wgpu::RenderPipeline)>,
            $vis bind_group: wgpu::BindGroup,
            $vis bind_layout: wgpu::BindGroupLayout,
            $vis globals: wgpu::Buffer,
            $vis atlas: wgpu::Texture,
            $vis uber: variant::Uber,
            $vis lcd: variant::Lcd,
            $vis pinned: Option<Vec<Option<wgpu::RenderPipeline>>>,
            $vis pinned_extra: Vec<(wgpu::TextureFormat, Vec<Option<wgpu::RenderPipeline>>)>,
            $vis kinds: Vec<RunKind>,
            $vis lcd_frame: bool,
            $vis frame_wake: Option<Arc<rune_core::live::Wake>>,
            $vis stand_in: wgpu::Texture,
            $vis image_sampler: wgpu::Sampler,
            $vis atlas_pages: Vec<(wgpu::Texture, wgpu::BindGroup)>,
            $vis images: Vec<Option<(wgpu::Texture, wgpu::BindGroup)>>,
            $vis image_batches: Vec<(std::ops::Range<u32>, BatchBind)>,
            $vis instances: rune_staging::GrowBuffer,
            $vis compact_glyphs: draw::compact_glyph::CompactGlyphState,
            #[cfg(any(test, feature = "test-hooks"))]
            $vis compact_glyphs_enabled: bool,
            $vis count: u32,
            $vis ground: Option<draw::ground::GroundFill>,
            $vis layers: layers::Layers,
            $vis srgb_blend: bool,
            $vis fade_stops: [f32; 2],
            $vis effects: Vec<(u32, Instance)>,
            $vis backdrops: Vec<Backdrop>,
            $vis backdrop_used: bool,
            $vis backdrop_blur: Option<backdrop_blur::BackdropBlur>,
            $vis breakers: breaker::Breakers,
            $vis uber_check: shader_check::UberCheck,
            $vis uber_check_seq: rune_core::machine::Seq,
            #[cfg(target_arch = "wasm32")]
            $vis uber_check_wake: shader_check::WakeSlot,
            $vis uploads: upload::Uploads,
            $vis fills: std::sync::Mutex<Option<fill::PendingFills>>,
            $vis device_key: DeviceKey,
            $vis prefer_backdrop_blit: bool,
            $vis host_hooks: Option<Arc<dyn host::HostDeviceHooks>>,
            $vis max_texture_dim: u32,
            $vis clear_quad: std::sync::OnceLock<wgpu::Buffer>,
            $vis damage: std::sync::Mutex<damaged::DamageState>,
            $vis pose: Option<Box<pose::PoseGpuState>>,
            $vis layer_encode_passes: std::sync::atomic::AtomicU64,
        }
    };
}

#[cfg(not(any(test, feature = "test-hooks")))]
def_renderer!(pub(crate));
#[cfg(any(test, feature = "test-hooks"))]
def_renderer!(pub);

impl Renderer {
    #[inline]
    pub fn device_key(&self) -> DeviceKey {
        self.device_key
    }

    #[doc(hidden)]
    #[inline]
    pub fn set_device_key(&mut self, key: DeviceKey) {
        self.device_key = key;
    }

    #[doc(hidden)]
    #[inline]
    pub fn set_prefer_backdrop_blit(&mut self, prefer: bool) {
        self.prefer_backdrop_blit = prefer;
    }

    /// Test-only: enables or disables routing eligible gray-glyph runs through the `24 B` compact
    /// GPU stream (default `true`), for 0-LSB pixel-parity comparison against the `128 B` wide path.
    /// Forgets both the wide instance upload baseline and any compact gray-glyph GPU state so
    /// the next `prepare` repopulates both buffers cleanly from scratch.
    pub(crate) fn forget_instances(&mut self) {
        self.uploads.forget_instances();
        self.forget_compact_glyphs();
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub fn set_compact_glyphs_enabled(&mut self, enabled: bool) {
        if self.compact_glyphs_enabled != enabled {
            self.compact_glyphs_enabled = enabled;
            self.forget_instances();
        }
    }

    #[doc(hidden)]
    #[inline]
    pub fn set_host_hooks(&mut self, hooks: Option<Arc<dyn host::HostDeviceHooks>>) {
        self.host_hooks = hooks;
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[inline]
    pub(crate) fn is_host_lost_or_terminal_failed(&self) -> bool {
        self.host_hooks
            .as_ref()
            .is_some_and(|h| h.is_lost_or_terminal_failed())
    }

    pub fn new(device: &wgpu::Device, format: wgpu::TextureFormat) -> Renderer {
        Self::try_new(device, format).unwrap_or_else(|error| renderer_init_failed(&error))
    }

    pub fn try_new(device: &wgpu::Device, format: wgpu::TextureFormat) -> Result<Renderer, String> {
        Self::try_new_classified(device, format).map_err(Into::into)
    }

    pub fn try_new_classified(
        device: &wgpu::Device,
        format: wgpu::TextureFormat,
    ) -> Result<Renderer, ShaderError> {
        Self::try_create(device, format, cfg!(target_os = "macos"))
    }

    pub fn set_srgb_blend(&mut self, enabled: bool) {
        let old_layer_fmt = self.layer_format();
        self.srgb_blend = enabled;
        if let Some(s) = &mut self.surfaces {
            s.set_srgb_blend(enabled);
        }
        if self.layer_format() != old_layer_fmt {
            self.invalidate_layer_format(old_layer_fmt);
        }
    }

    #[inline]
    pub fn layer_format(&self) -> wgpu::TextureFormat {
        if self.layers.secondary_hdr {
            wgpu::TextureFormat::Rgba16Float
        } else {
            layers::format_for(self.format, self.srgb_blend)
        }
    }

    pub fn set_fade_stops(&mut self, stops: [f32; 2]) {
        self.fade_stops = stops;
    }

    #[doc(hidden)]
    pub fn set_element_shaders(&mut self, shaders: &[ElementShaderDraw]) {
        self.layers.pending_shaders.clear();
        self.layers.pending_shaders.extend_from_slice(shaders);
    }

    #[doc(hidden)]
    pub fn set_layer_masks(&mut self, masks: &[LayerMaskDraw]) {
        self.layers.pending_masks.clear();
        self.layers.pending_masks.extend_from_slice(masks);
    }

    #[doc(hidden)]
    pub fn set_layer_motion_blurs(&mut self, blurs: &[LayerMotionBlurDraw]) {
        self.layers.pending_motion_blurs.clear();
        self.layers.pending_motion_blurs.extend_from_slice(blurs);
    }

    #[doc(hidden)]
    pub fn set_layer_scroll_fade_blurs(&mut self, blurs: &[LayerScrollFadeBlurDraw]) {
        self.layers.pending_scroll_fade_blurs.clear();
        self.layers
            .pending_scroll_fade_blurs
            .extend_from_slice(blurs);
    }

    pub fn fade_stops(&self) -> [f32; 2] {
        self.fade_stops
    }

    #[doc(hidden)]
    pub fn new_classic(device: &wgpu::Device, format: wgpu::TextureFormat) -> Renderer {
        Self::try_new_classic(device, format).unwrap_or_else(|error| renderer_init_failed(&error))
    }

    #[doc(hidden)]
    pub fn try_new_classic(
        device: &wgpu::Device,
        format: wgpu::TextureFormat,
    ) -> Result<Renderer, String> {
        Self::try_create(device, format, true).map_err(Into::into)
    }
}

/// Out-of-line panic for [`Renderer::new`] and [`Renderer::new_classic`], so the formatting
/// machinery stays off both constructors.
#[cold]
#[inline(never)]
fn renderer_init_failed(error: &str) -> ! {
    panic!("{error}")
}

pub fn corner_extent(radius: f32) -> f32 {
    if radius < 0.0 {
        -radius * CONTINUOUS_K
    } else {
        radius
    }
}

pub const CONTINUOUS_K: f32 = instance::shader_consts::CONTINUOUS_K;

#[cfg(feature = "frame-profile")]
pub(crate) fn pinned_forced() -> Option<bool> {
    static FORCED: std::sync::OnceLock<Option<bool>> = std::sync::OnceLock::new();
    *FORCED.get_or_init(|| match rune_core::env::var("RUNE_PINNED").as_deref() {
        Some("all") => Some(true),
        Some("off") => Some(false),
        _ => None,
    })
}

#[cfg(feature = "frame-profile")]
static PINNED_DRAWN: [std::sync::atomic::AtomicU64; 2] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 2];

#[cfg(feature = "frame-profile")]
pub(crate) fn glyph_pack_env_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("RUNE_GLYPH_PACK_STATS").is_some())
}

#[cfg(feature = "frame-profile")]
static GLYPH_PACK_REPORT: std::sync::Mutex<GlyphPackStats> =
    std::sync::Mutex::new(GlyphPackStats::new());

#[cfg(feature = "frame-profile")]
pub(crate) fn record_glyph_pack_report(stats: &GlyphPackStats) {
    if glyph_pack_env_enabled()
        && let Ok(mut guard) = GLYPH_PACK_REPORT.lock()
    {
        guard.merge(stats);
    }
}

#[cfg(feature = "frame-profile")]
#[doc(hidden)]
pub fn report_pinned() {
    static FRAMES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let frame = FRAMES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let pinned_env = std::env::var_os("RUNE_PINNED").is_some();
    let pack_env = glyph_pack_env_enabled();
    if (!pinned_env && !pack_env) || frame % 60 != 0 {
        return;
    }
    if pinned_env {
        let [whole, split] =
            [0, 1].map(|i| PINNED_DRAWN[i].swap(0, std::sync::atomic::Ordering::Relaxed));
        eprintln!(
            "rune-pinned: {split} instances split into runs, {whole} drawn unsplit (frame {frame})"
        );
    }
    if pack_env && let Ok(mut guard) = GLYPH_PACK_REPORT.lock() {
        let snap = std::mem::take(&mut *guard);
        if snap.emitted_draws > 0 || snap.actual_upload_spans > 0 {
            eprintln!("rune-glyph-pack (frame {frame}): {}", snap.format_summary());
        }
    }
}
