//! The instanced wgpu renderer, with lazy bounded group layers and offscreen readback.

use crate::pixels::ImageAtlas;
use crate::text::{ATLAS_SIZE, Atlas};

mod backdrop_blur;
mod breaker;
mod damaged;
mod device;
mod draw;
mod dxbc;
mod effect_warm;
pub(crate) mod element_shader;
mod fill;
mod first_use;
pub(crate) mod loss_latch;
mod gpu_loss;
mod instance;
pub(crate) mod layers;
mod metallib;
mod offscreen;
mod outlines;
mod pass;
mod pipelines;
pub(crate) mod pose;
pub mod residency;
mod renderer_kind;
// The kept frame it checks exists on every desktop target (`damaged`).
#[cfg(not(target_arch = "wasm32"))]
mod pixel_check;
#[cfg(target_os = "macos")]
mod prewarm;
#[cfg(not(any(target_os = "macos", target_arch = "wasm32")))]
#[path = "render/warm.rs"]
mod prewarm;
#[cfg(target_arch = "wasm32")]
mod prewarm {
    pub(super) fn start() {}
    pub(super) fn discard() {}
}
mod shader_check;
mod surface_setup;
mod uber_wgsl;
mod upload;
mod variant;
#[cfg(any(target_os = "linux", all(test, not(target_arch = "wasm32"))))]
mod vulkan_icd;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) mod warm_machine;
pub(crate) mod warmup;
#[cfg(test)]
mod wgsl_minify;
#[cfg(target_os = "macos")]
mod windfoil_metallib;

#[cfg(not(target_arch = "wasm32"))]
pub(crate) mod csd_corners;
pub(crate) mod gpu_events;
pub(crate) mod layer_blur;
pub(crate) mod subtree_readback;
pub(crate) mod surface_alpha;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) mod translucency;

pub mod cpu_boot;
#[cfg(any(target_os = "windows", test))]
#[cfg_attr(not(target_os = "windows"), allow(unused_imports))]
pub(crate) use layers::isolated_surfaces;
pub use loss_latch::GpuLossPolicy;
pub(crate) use upload::occluder_opaque_box_max_area;

#[cfg(test)]
mod abi_tests;
#[cfg(test)]
mod backdrop_tests;
#[cfg(test)]
mod draw_tests;
#[cfg(test)]
mod draw_triangle_pinned_tests;
#[cfg(test)]
mod external_gpu_tests;
#[cfg(all(test, not(target_arch = "wasm32")))]
mod image_p3_tests;
#[cfg(all(test, not(target_arch = "wasm32")))]
mod image_scaled_tests;
#[cfg(test)]
mod image_tests;
#[cfg(test)]
#[path = "render/native_surface_tests.rs"]
mod native_surface;
#[cfg(test)]
mod opacity_tests;
#[cfg(test)]
mod prewarm_tests;
#[cfg(test)]
mod residency_tests;
#[cfg(test)]
pub(crate) use prewarm_tests::lock_prewarm_for_test;
#[cfg(test)]
mod vs_clip_tests;
#[cfg(test)]
#[path = "render/warm_tests.rs"]
mod warm_tests;
#[cfg(all(test, not(target_arch = "wasm32")))]
mod webgl_shader_tests;

use draw::RunKind;
use pass::{ActivePass, Backdrop};

pub(crate) use damaged::KeptDraw;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) use damaged::restore_via_copy as damage_restore_via_copy;
#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(not(any(test, target_vendor = "apple")), allow(dead_code))]
#[inline]
pub(crate) fn backdrop_blur_visible(instance: &Instance, viewport: (u32, u32)) -> bool {
    backdrop_blur::plan_region(instance, viewport).is_some()
}
pub(crate) use damaged::MAX_RECTS;
pub(crate) use damaged::supports_clear;
#[cfg(target_arch = "wasm32")]
pub(crate) use pipelines::cache::without_cache as without_pipeline_cache;
#[cfg(any(target_os = "android", target_os = "linux"))]
pub(crate) use pipelines::cache::flush_pipeline_cache_async;
pub(crate) use pipelines::cache::{note_pipeline_compiled, wgpu_pipeline_cache};
#[cfg(target_os = "android")]
pub(crate) use pipelines::vulkan_cache::validate_cache_dir as validate_vulkan_cache_dir;
#[cfg(any(target_os = "android", target_os = "linux"))]
pub(crate) use uber_wgsl::vulkan_shader_fingerprint;
pub(crate) use shader_check::ShaderError;
pub(crate) use surface_setup::SurfaceSetupError;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) use surface_setup::format_window_setup_error;
#[cfg(target_os = "windows")]
pub(crate) use surface_setup::with_wine_hwnd_hint;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) use device::cancel_prewarm;
pub(crate) use device::choose_gpu_backend;
pub(crate) use device::discard_prewarm;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) use device::reopen_prewarm;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) use device::shutdown_prewarm;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) use warm_machine::ShutdownOutcome;
pub(crate) use instance::Globals;
pub(crate) use instance::INSTANCE_WORDS;
pub(crate) use instance::effect_mark;
pub(crate) use instance::end_layer;
pub(crate) use instance::pack_u64_f32;
pub(crate) use instance::shader_consts;
pub(crate) use instance::{
    LayerTransform, affine_bounds, homography_bounds_f64, homography_jacobian_2x2,
    invert_affine_2x3, invert_homography_3x3, mul_homography_3x3, perspective_approx_affine,
    perspective_bounds, unturn_point_2x3, unturn_point_3x3,
};
#[cfg(test)]
pub(crate) use instance::{LAYER_AFFINE_PARAM, LAYER_PERSPECTIVE_PARAM, translate_homography_3x3};
pub(crate) use instance::unpack_u64_f32;
pub(crate) use instance::word;
pub(crate) use subtree_readback::SubtreeCapture;
pub(crate) use element_shader::{ElementShaderDraw, LAYER_SHADER_PARAM};
pub(crate) use layers::mask::{LAYER_MASK_PARAM, LayerMaskDraw};
pub(crate) use layers::motion_blur::{LAYER_MOTION_BLUR_PARAM, LayerMotionBlurDraw};
pub(crate) use layers::scroll_fade_blur::{LAYER_SCROLL_FADE_BLUR_PARAM, LayerScrollFadeBlurDraw, MIN_SCROLL_FADE_BLUR_PX, ScrollFadeBlurEdge, ScrollFadeExemptRange};
pub(crate) use layers::{MAX_CACHE_DIM, can_tile_cache_bounds, tiled_cache_resident};
#[cfg(not(target_arch = "wasm32"))]
pub(crate) use warmup::park_gpu;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) use warmup::live_surface_gpu;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) use warmup::surface_gpu;
#[cfg(target_os = "linux")]
pub(crate) use warmup::{warm_gpu_made, warm_gpu_then};

pub use backdrop_blur::MAX_BACKDROP_BLURS;
pub use device::Gpu;
pub use device::prewarm_gpu;
pub use device::prewarm_gpu_on;
pub use device::set_gpu_experimental_features;
pub use device::set_gpu_limits;
pub use device::set_gpu_memory_policy;
pub use device::set_gpu_power_preference;
pub use device::set_pipeline_cache;
pub use effect_warm::PrewarmEffects;
pub use element_shader::ELEMENT_SHADER_PRELUDE_WGSL;
pub use renderer_kind::RendererKind;
pub use residency::{
    GpuResourceBytes, GpuResourceClass, GpuResourceKind, GpuResourceUsage, LedgerSummary,
    MemoryDomain, OwnerResidency, ResidencyLedger, ResourceOwner, SharedAllocation,
    SharedHandleKey, WindowResidency, mip_chain_bytes, residency_ledger_snapshot,
    residency_tracking_enabled, set_residency_tracking, texture_logical_bytes,
    window_residency_snapshot,
};
#[doc(hidden)]
pub use fill::FillDrift;
pub use first_use::builtin_wgsl_hash;
pub use first_use::make_layer_blur;
pub use first_use::make_straight_alpha;
pub use first_use::precompiled_misses;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) use gpu_loss::RecoverWake;
pub use instance::ClipCurve;
pub use instance::Instance;
pub use instance::KIND_BACKDROP_BLUR;
pub use instance::KIND_DASHED;
pub use instance::KIND_EFFECT;
pub use instance::KIND_GLYPH;
pub use instance::KIND_GRADIENT;
pub use instance::KIND_IMAGE;
pub use instance::KIND_INSET;
pub use instance::KIND_LAYER;
pub use instance::KIND_LAYER_END;
pub use instance::KIND_RADIAL;
pub use instance::KIND_RECT;
pub use instance::KIND_SEGMENT;
pub use instance::KIND_SHADOW;
pub use instance::KIND_TRIANGLE;
pub use instance::Kind;
pub use instance::LayerSpec;
pub use instance::NO_CLIP;
pub(crate) use instance::STOP_FADE_BIAS;
pub(crate) use instance::f16_bits_to_f32;
pub use instance::pack_clip_radii;
pub use instance::pack_fade;
pub use instance::unpack_clip_radii;
pub use instance::unpack_fade;
pub use draw::{
    COMPACT_GLYPH_BYTES, COMPACT_MAX_STYLES, COMPACT_STYLE_ENTRY_BYTES,
    GLYPH_PACK_SAVED_BYTES_PER_GLYPH, GlyphPackReasonBucket, GlyphPackRejectReasons,
    GlyphPackStats, LogicalGlyphStats, WIDE_INSTANCE_BYTES, classify_logical_instances,
};
pub use layers::LayerStats;
pub use offscreen::OFFSCREEN_FORMAT;
pub use offscreen::OFFSCREEN_FORMAT_LINEAR;
pub use offscreen::Offscreen;
pub use offscreen::write_png;

/// Native Metal backend interop for wrapping caller-owned textures (such as Apple `IOSurface` /
/// `CVPixelBuffer` textures from VideoToolbox) and encoding GPU event waits and signals without
/// depending directly on `rune-gpu`.
#[cfg(all(target_vendor = "apple", feature = "metal-backend"))]
pub mod metal {
    pub use crate::gpu::metal::{
        Obj, Owner, raw_device, signal_event_on_finish, texture_from_raw, wait_for_event,
    };
}
pub use rune_core::Blend;
pub use rune_core::BlendMode;
pub use warmup::shutdown_gpu;
pub use warmup::warm_gpu;
pub use warmup::warm_gpu_cache;
pub use warmup::{prewarm_gpu_with, warm_gpu_with};

/// Rows the first glyph atlas page's texture starts with: a window that shows a few labels holds
/// 512 KiB of it, not 4 MiB. It doubles as its shelves fill, up to `ATLAS_SIZE` (`prepare`).
pub(crate) const ATLAS_START_ROWS: u32 = 256;

/// `RUNE_LOOP_CHECK=2` found a picture that differed from the whole frame's (`pixel_check`), so the
/// process's exit code is 3.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn loop_pixel_check_failed() -> bool {
    pixel_check::failed()
}

/// The original three kinds the frame pass has a pipeline of its own for (retained at length 3 for
/// API stability; `regen_dxbc` uses [`DXBC_PINNED_KINDS`]).
#[doc(hidden)]
pub const PINNED_KINDS: [u32; 3] = variant::PINNED;

/// All primitive kinds with precompiled DX12 pinned fragment shaders (`regen_dxbc` compiles each).
#[doc(hidden)]
pub const DXBC_PINNED_KINDS: &[u32] = &variant::DXBC_PINNED_KINDS;

/// BLAKE3 of the WGSL the frame pass's pipeline pinned to `kind` compiles from (`variant::pinned_wgsl`, `\r\n` read as
/// `\n`): what `regen_dxbc` records beside each pinned fragment and `dxbc::uber_pinned_slot` checks before using one.
#[doc(hidden)]
pub fn pinned_wgsl_blake3(kind: u32) -> Option<String> {
    variant::pinned_wgsl(kind).map(|wgsl| blake3::hash(wgsl.replace("\r\n", "\n").as_bytes()).to_hex().to_string())
}

/// Premultiplied alpha-channel source-over (`sa + da * (1 - sa)`), matching
/// `wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING.alpha`.
const PREMUL_ALPHA_OVER: wgpu::BlendComponent = wgpu::BlendComponent {
    src_factor: wgpu::BlendFactor::One,
    dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha,
    operation: wgpu::BlendOperation::Add,
};

/// Fixed-function [`wgpu::BlendState`] preset for a premultiplied [`BlendMode`].
pub(crate) fn blend_mode_state(mode: BlendMode) -> wgpu::BlendState {
    match mode {
        BlendMode::Normal => wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING,
        BlendMode::PlusLighter => {
            let add = wgpu::BlendComponent {
                src_factor: wgpu::BlendFactor::One,
                dst_factor: wgpu::BlendFactor::One,
                operation: wgpu::BlendOperation::Add,
            };
            wgpu::BlendState { color: add, alpha: add }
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

pub(crate) fn blend_state(blend: Blend) -> wgpu::BlendState {
    blend_mode_state(BlendMode::from(blend))
}

/// WGSL for clipping like Rune does: `sd_rounded`, `sd_slanted`, `ramp` and `clip_alpha(p, clip, fade)`. `p` is
/// a window device-pixel position, `clip` an instance's `clip` and `fade` (`vec4<u32>`) its packed
/// soft edges and rounded-clip radius, so a compositor shader cuts its effect with the same
/// rectangle, feathers and circular or continuous corners as the primitives around it. Prepend it
/// to the shader source.
pub const CLIP_WGSL: &str = uber_wgsl::CLIP;

/// The WGSL the precompiled DX12 bytecode is compiled from (Windfoil's, CRLF read as LF), its
/// BLAKE3 and the hash of its pipeline layout, as the bytecode records them;
/// `examples/regen_dxbc.rs` regenerates that bytecode from them.
#[cfg(target_os = "windows")]
#[doc(hidden)]
pub fn uber_shader_identity() -> (&'static str, &'static str, u64) {
    (variant::windfoil_wgsl(), uber_wgsl::WINDFOIL_BLAKE3, variant::windfoil_abi_hash())
}

/// Where a compositor is asked to draw an effect slot (`Renderer::draw_range_with`).
pub struct EffectSite<'a> {
    /// The slot's position in the painter stream.
    pub index: u32,
    /// The slot's record (`KIND_EFFECT`): rect, radii, clip and fade.
    pub instance: &'a Instance,
    /// The slot's `El::effect` tag, so a compositor can find the resources it keeps for it.
    pub mark: u32,
    /// The slot's `El::effect_data` payload, as the element was last built. A slot playing its
    /// exit transition keeps the payload it had when it was removed.
    pub data: [f32; 4],
    /// Device pixels per point at this slot (`instance.params[3]`: `Env::scale` times any
    /// element or ancestor `scale` / `live_scale`).
    pub scale: f32,
    /// Paint opacity this slot's compositor should apply (`0.0..=1.0`, `instance.fill[3]`).
    /// Always `1.0` unless the slot opted into [`El::effect_applies_opacity(true)`](crate::El::effect_applies_opacity)
    /// and is fading on its own; when `in_layer` is `true`, any enclosing layer's opacity is
    /// still applied by Rune when that layer composites.
    pub opacity: f32,
    /// Tangent of the slot's horizontal box slant (`El::slant(radians).tan()`, `instance.border[2]`),
    /// positive leaning the top edge right and `0.0` when upright. Pass directly to `sd_slanted`
    /// in [`CLIP_WGSL`].
    pub slant: f32,
    /// Format of the pass being recorded.
    pub format: wgpu::TextureFormat,
    /// Window device-pixel position of this pass's top-left pixel: zero in the frame target,
    /// the layer's bounds origin inside an isolated layer. Subtract it from window coordinates.
    pub origin: [f32; 2],
    /// Size of this pass's target in device pixels.
    pub size: [u32; 2],
    /// The scissor Rune set for the slot (`[x, y, width, height]` in this pass's target pixels):
    /// its clip rectangle, cut to the region the frame redraws. A hook that sets a scissor of its
    /// own keeps inside this one: on a partial frame (`Compositor::partial_frames`), drawing
    /// outside it would paint over pixels the frame keeps from the last.
    pub scissor: [u32; 4],
    /// True inside an isolated layer: the pass is that layer's offscreen target.
    pub in_layer: bool,
    /// Whether colours are sRGB-encoded for blending (`Renderer::srgb_blend`). Choose a
    /// pipeline's encoding from this: encode the shader's output when it's true, write linear
    /// values when it's false. Don't use `format.is_srgb()`: an HDR isolated layer's `Rgba16Float`
    /// target is non-sRGB regardless of `srgb_blend`, and holds whichever encoding the frame uses.
    pub srgb_blend: bool,
    /// Viewport-sized copy of the pass's target up to this slot when the slot asked for a
    /// backdrop (`El::effect_backdrop(true)`, `instance.params[0] != 0.0`) and the pass was run
    /// with a command encoder (`Renderer::draw_with`, `Renderer::draw_with_backdrop`,
    /// `Renderer::draw_target_range_with`, or `Renderer::encode_layers_with`). Has the same
    /// `format` as the pass (`Rgba8UnormSrgb` / `*Srgb` / `Rgba16Float` in linear frames,
    /// `Rgba8Unorm` / `Bgra8Unorm` / `Rgba16Float` holding sRGB-encoded premultiplied values when
    /// `srgb_blend` is true; pass it directly to
    /// `FxRenderer::blur_backdrop` or `FxRenderer::set_layer_backdrop`). Inside an isolated layer
    /// (`in_layer: true`), holds that layer's offscreen target copied at `origin` in window
    /// coordinates. Includes `wgpu::TextureUsages::COPY_SRC` so a compositor can copy regions out
    /// of `backdrop.texture()` with `CommandEncoder::copy_texture_to_texture` during
    /// `EffectPhase::Backdrop`.
    pub backdrop: Option<&'a wgpu::TextureView>,
    /// Packed explicit scroll-fade stops (`Runtime::fade_stops`) for this frame, matching
    /// `clip_alpha_stops` in `CLIP_WGSL` (`[0.0, 0.0]` when no scroller uses `ScrollFade::stops`).
    pub fade_stops: [f32; 2],
}

/// Called at each effect slot, with the pass open and everything painted before the slot already
/// recorded, and the scissor set to the slot's clip rectangle (`EffectSite::scissor`; a slot
/// clipped away entirely, or on a partial frame outside what it redraws, is skipped). Soft edges and rounded corners on a slot outside a layer are the hook's to apply
/// (`CLIP_WGSL`). It may record draws; the viewport and scissor are reset to the full target after.
pub type EffectHook<'h> = dyn FnMut(&mut wgpu::RenderPass<'_>, &EffectSite<'_>) + 'h;

/// Phase of an effect slot callback in `Renderer::draw_with_backdrop`,
/// `Renderer::encode_layers_with_backdrop`, and `Renderer::draw_target_range_with`.
pub enum EffectPhase<'a, 'p> {
    /// Outside the render pass, right after the target up to a backdrop slot
    /// (`El::effect_backdrop(true)`) was copied into `site.backdrop` and before the pass re-opens
    /// with `LoadOp::Load` (e.g. for `FxRenderer::blur_backdrop`).
    Backdrop(&'a mut wgpu::CommandEncoder),
    /// Inside the open render pass at the slot's painter position, with the scissor set to the
    /// slot's clip rectangle.
    Draw(&'a mut wgpu::RenderPass<'p>),
}

/// Called at each effect slot: first with `EffectPhase::Backdrop(encoder)` while the pass is
/// closed if the slot requested a backdrop (`El::effect_backdrop(true)`), then with
/// `EffectPhase::Draw(pass)` inside the open pass.
pub type EffectBackdropHook<'h> = dyn FnMut(EffectPhase<'_, '_>, &EffectSite<'_>) + 'h;

#[derive(Clone, Copy, PartialEq, Eq)]
enum BatchBind {
    /// Glyph atlas page 0 with image atlas page `usize`.
    Image(usize),
    /// Secondary glyph atlas page `usize` (index in `atlas_pages`, i.e. glyph page - 1).
    Glyph(usize),
}

pub struct Renderer {
    /// Post-first-frame background effect-pipeline warmer: listed first so its Drop drains
    /// any active worker before GPU resources on this renderer drop.
    effect_warm: effect_warm::EffectWarm,
    /// Background pinned-pipeline worker (`variant::start_pinned`): listed ahead of GPU handles so
    /// its Drop cancels remaining slots and joins every worker before GPU resources or the process
    /// tear down.
    pinned_building: variant::PinnedState,
    /// Background custom `El::shader` pipeline compiler: listed ahead of GPU handles so its Drop
    /// cancels queued shaders and joins the worker before GPU resources or the process tear down.
    element_shader_worker: element_shader::CompileWorker,
    first_frame_submitted: std::sync::atomic::AtomicBool,
    surfaces: Option<crate::native_surface::SurfaceRenderer>,
    /// Per-device native surface texture importer for compositors (`surface_texture`), adopted
    /// into `surfaces` if a view also draws `El::native_surface`.
    surface_importer: Option<crate::native_surface::SurfaceImporter>,
    /// The native surface renderer while its pipeline compiles (`build_surfaces`).
    surfaces_building: Option<crate::native_surface::Building>,
    pipeline: wgpu::RenderPipeline,
    format: wgpu::TextureFormat,
    /// Retained while compiling during startup/format bursts; cleared when a window rests
    /// (`give_back`) or parks (`clear_for_park`) and recreated lazily on demand if an uncached
    /// pipeline (new `TextureFormat` or blend/effect variant) needs to be compiled.
    shader: Option<dxbc::Shaders>,
    layout: wgpu::PipelineLayout,
    vertex_entry: &'static str,
    uber_key: pipelines::cache::UberKey,
    #[cfg(not(target_arch = "wasm32"))]
    pipeline_cache: Option<pipelines::cache::WeakCache>,
    /// Pipelines for other target formats a compositor draws into (`add_format`).
    extra: Vec<(wgpu::TextureFormat, wgpu::RenderPipeline)>,
    bind_group: wgpu::BindGroup,
    bind_layout: wgpu::BindGroupLayout,
    globals: wgpu::Buffer,
    atlas: wgpu::Texture,
    /// Which uber shader draws (`variant::Uber`), with the outline store's texture under Windfoil.
    uber: variant::Uber,
    /// Windfoil's subpixel pipeline for the window (`variant::Lcd`), and whether this frame's
    /// text draws subpixel masks.
    lcd: variant::Lcd,
    /// The frame pass's pipelines pinned to one kind each (`variant::PINNED`), once their thread has made them
    /// (`variant::start_pinned`); empty where there's no bytecode for them, None until they arrive.
    pinned: Option<Vec<Option<wgpu::RenderPipeline>>>,
    /// Those of the formats `extra` keeps a frame pipeline for, so a switch back makes none.
    pinned_extra: Vec<(wgpu::TextureFormat, Vec<Option<wgpu::RenderPipeline>>)>,
    /// Each instance's pipeline-selection class, as batched: where a run of one pipeline starts and ends.
    kinds: Vec<RunKind>,
    lcd_frame: bool,
    /// The window's wake, for work a frame starts on another thread (set_frame_wake).
    frame_wake: Option<std::sync::Arc<crate::live::Wake>>,
    /// The 1×1 image the base bind group holds until the first image page.
    stand_in: wgpu::Texture,
    /// Shared linear clamp sampler for hardware-filtered `KIND_IMAGE` atlas sampling.
    image_sampler: wgpu::Sampler,
    /// Secondary glyph atlas pages (`1..`).
    atlas_pages: Vec<(wgpu::Texture, wgpu::BindGroup)>,
    /// Stable image pages; the initial bind group uses a 1×1 stand-in.
    images: Vec<Option<(wgpu::Texture, wgpu::BindGroup)>>,
    image_batches: Vec<(std::ops::Range<u32>, BatchBind)>,
    instances: rune_staging::GrowBuffer,
    count: u32,
    /// Prepared opaque full-target root fill (`instances[0]`) eligible to skip on a matching clear.
    ground: Option<draw::ground::GroundFill>,
    layers: layers::Layers,
    srgb_blend: bool,
    fade_stops: [f32; 2],
    /// Effect slots of the uploaded instances, by index.
    effects: Vec<(u32, Instance)>,
    /// Pooled viewport-sized backdrop copies, allocated only when a slot sets `effect_backdrop`
    /// or an element sets `backdrop_blur`.
    backdrops: Vec<Backdrop>,
    /// The last prepared frame had an effect reading the backdrop: a rest keeps the copies.
    backdrop_used: bool,
    /// Pipelines and pyramid for backdrop blur records, built on the first one.
    backdrop_blur: Option<backdrop_blur::BackdropBlur>,
    /// Which lazily built pipelines the device took (`breaker`).
    breakers: breaker::Breakers,
    /// Health of the primary uber shader and pipeline (`shader_check`), tracking async WebGPU
    /// error scopes on the web.
    uber_check: shader_check::UberCheck,
    uber_check_seq: crate::machine::Seq,
    #[cfg(target_arch = "wasm32")]
    uber_check_wake: shader_check::WakeSlot,
    uploads: upload::Uploads,
    /// Atlas fills `prepare` staged, recorded into the frame's encoder with the uploads.
    fills: std::sync::Mutex<Option<fill::PendingFills>>,
    /// Identity of the device this renderer draws on (`Frame::device_key`): shared across
    /// renderers attached to the same `Gpu`, and unique per standalone `Renderer::new`.
    device_key: crate::compose::DeviceKey,
    /// Host GPU instance, adapter, and callback state attached once per renderer setup.
    gpu_host: Option<gpu_loss::GpuHost>,
    /// The device's largest 2D texture, read once: in a browser each `Device::limits` reads every
    /// limit from JavaScript (about 35 µs), which a frame's layers used to pay.
    max_texture_dim: u32,
    /// The one instance per rectangle that clears a damaged one (`arm_damage`), made on first use.
    clear_quad: std::sync::OnceLock<wgpu::Buffer>,
    /// The kept frame and the rectangles the next `draw` may redraw alone (`damaged`).
    damage: std::sync::Mutex<damaged::DamageState>,
    /// Lazily allocated 16 B GPU pose projection state for one armed retained layer (`None` when unused).
    pose: Option<Box<pose::PoseGpuState>>,
    /// Cumulative offscreen layer render passes begun inside `encode_layers_timed`.
    layer_encode_passes: std::sync::atomic::AtomicU64,
}

impl Renderer {
    /// `Frame::device_key`: a renderer belongs to one device, and a new device gets a new one.
    pub fn device_key(&self) -> crate::compose::DeviceKey {
        self.device_key
    }

    /// Creates a renderer for `device` drawing into `format`, panicking if the GPU rejects
    /// Rune's last-resort uber shader or pipeline. Windows and headless runs use [`Self::try_new`].
    ///
    /// Blending defaults to sRGB-encoded (`srgb_blend() == true`) for 8-bit non-sRGB targets
    /// (`Rgba8Unorm` / [`OFFSCREEN_FORMAT`] and `Bgra8Unorm`), and to linear light
    /// (`srgb_blend() == false`) for `*Srgb` (`Rgba8UnormSrgb` / [`OFFSCREEN_FORMAT_LINEAR`],
    /// `Bgra8UnormSrgb`) and floating-point HDR (`Rgba16Float`) targets. Override with
    /// [`Self::set_srgb_blend`].
    ///
    /// ```no_run
    /// use rune::render::{Gpu, OFFSCREEN_FORMAT, OFFSCREEN_FORMAT_LINEAR, Renderer};
    ///
    /// let gpu = Gpu::headless();
    /// let srgb = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    /// assert!(srgb.srgb_blend());
    /// let linear = Renderer::new(&gpu.device, OFFSCREEN_FORMAT_LINEAR);
    /// assert!(!linear.srgb_blend());
    /// ```
    pub fn new(device: &wgpu::Device, format: wgpu::TextureFormat) -> Renderer {
        Self::try_new(device, format).unwrap_or_else(|error| panic!("{error}"))
    }

    /// Creates a renderer for `device` drawing into `format`, returning an error instead of
    /// leaving an invalid pipeline if the GPU rejects Rune's last-resort uber shader or pipeline.
    ///
    /// Blending follows the same format default as [`Self::new`]: sRGB-encoded for `Rgba8Unorm`
    /// and `Bgra8Unorm`, linear light for `*Srgb` and floating-point targets.
    ///
    /// On native devices and WebGL2 the shader and pipeline are checked synchronously inside
    /// validation, out-of-memory and internal error scopes. On browser WebGPU, error scopes
    /// resolve asynchronously and are checked by the web host without blocking startup.
    pub fn try_new(device: &wgpu::Device, format: wgpu::TextureFormat) -> Result<Renderer, String> {
        Self::try_new_classified(device, format).map_err(Into::into)
    }

    pub(crate) fn try_new_classified(device: &wgpu::Device, format: wgpu::TextureFormat) -> Result<Renderer, ShaderError> {
        Self::try_create(device, format, cfg!(target_os = "macos"))
    }

    /// Overrides whether colours are sRGB-encoded for blending (`true` by default for
    /// [`OFFSCREEN_FORMAT`] / `Rgba8Unorm` and `Bgra8Unorm`; `false` by default for
    /// [`OFFSCREEN_FORMAT_LINEAR`] / `*Srgb` and `Rgba16Float`). Also updates the renderer's
    /// native surface pipeline when present.
    ///
    /// ```no_run
    /// use rune::render::{Gpu, OFFSCREEN_FORMAT_LINEAR, Renderer};
    ///
    /// let gpu = Gpu::headless();
    /// let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT_LINEAR);
    /// renderer.set_srgb_blend(false);
    /// assert!(!renderer.srgb_blend());
    /// ```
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

    /// Texture format used for isolated layer targets (`El::opacity`, `El::blur`, `El::cache`,
    /// `El::shader`, rounded clips, transforms) and `BackdropBlur` pyramids for the renderer's
    /// current surface format and blend mode: matches `self.format` on 8-bit SDR surfaces whose
    /// transfer agrees with `srgb_blend()` (`Bgra8Unorm` / `Rgba8Unorm` when `srgb_blend()` is
    /// true, `Bgra8UnormSrgb` / `Rgba8UnormSrgb` when `srgb_blend()` is false) so no extra uber
    /// pipeline is compiled, falls back to `Rgba8Unorm` / `Rgba8UnormSrgb` on mismatched SDR
    /// overrides, and uses `Rgba16Float` on HDR, wide-color, 10-bit (`Rgb10a2Unorm`), or whenever
    /// a non-8-bit secondary format was registered via [`Self::add_format`].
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

    /// Supplies this frame's custom `El::shader` draw records ahead of `prepare` / `prepare_ui`.
    pub(crate) fn set_element_shaders(&mut self, shaders: &[ElementShaderDraw]) {
        self.layers.pending_shaders.clear();
        self.layers.pending_shaders.extend_from_slice(shaders);
    }

    /// Supplies this frame's linear-gradient alpha mask records ahead of `prepare` / `prepare_ui`.
    pub(crate) fn set_layer_masks(&mut self, masks: &[LayerMaskDraw]) {
        self.layers.pending_masks.clear();
        self.layers.pending_masks.extend_from_slice(masks);
    }

    /// Supplies this frame's shutter motion-blur records ahead of `prepare` / `prepare_ui`.
    pub(crate) fn set_layer_motion_blurs(&mut self, blurs: &[LayerMotionBlurDraw]) {
        self.layers.pending_motion_blurs.clear();
        self.layers.pending_motion_blurs.extend_from_slice(blurs);
    }

    /// Supplies this frame's progressive scroll-fade blur records ahead of `prepare` / `prepare_ui`.
    pub(crate) fn set_layer_scroll_fade_blurs(&mut self, blurs: &[LayerScrollFadeBlurDraw]) {
        self.layers.pending_scroll_fade_blurs.clear();
        self.layers.pending_scroll_fade_blurs.extend_from_slice(blurs);
    }

    pub fn fade_stops(&self) -> [f32; 2] {
        self.fade_stops
    }

    /// A renderer that starts with the Classic uber shader, as on macOS, and builds Windfoil when
    /// text first draws from outlines (render/variant.rs); for checking that path elsewhere.
    #[doc(hidden)]
    pub fn new_classic(device: &wgpu::Device, format: wgpu::TextureFormat) -> Renderer {
        Self::try_new_classic(device, format).unwrap_or_else(|error| panic!("{error}"))
    }

    /// Like [`Self::new_classic`], returning an error if the GPU rejects the Classic shader or
    /// pipeline.
    #[doc(hidden)]
    pub fn try_new_classic(device: &wgpu::Device, format: wgpu::TextureFormat) -> Result<Renderer, String> {
        Self::try_create(device, format, true).map_err(Into::into)
    }
}

/// How far a corner of radius `radius` reaches along each edge. Radii are signed: a negative
/// radius draws Apple's continuous corner, whose curve starts `CONTINUOUS_K` times the radius from
/// the corner (`CONTINUOUS_K` in clip.wgsl).
pub(crate) fn corner_extent(radius: f32) -> f32 {
    if radius < 0.0 { -radius * CONTINUOUS_K } else { radius }
}

pub(crate) const CONTINUOUS_K: f32 = instance::shader_consts::CONTINUOUS_K;

/// Frame-profile builds: `RUNE_PINNED` forcing the split on (`all`) or off (`off`), and the instances drawn
/// unsplit and split since the last report (`report_pinned`).
#[cfg(feature = "frame-profile")]
pub(super) fn pinned_forced() -> Option<bool> {
    static FORCED: std::sync::OnceLock<Option<bool>> = std::sync::OnceLock::new();
    *FORCED.get_or_init(|| match rune_core::env::var("RUNE_PINNED").as_deref() { Some("all") => Some(true), Some("off") => Some(false), _ => None })
}

#[cfg(feature = "frame-profile")]
static PINNED_DRAWN: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

#[cfg(feature = "frame-profile")]
pub(super) fn glyph_pack_env_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("RUNE_GLYPH_PACK_STATS").is_some())
}

#[cfg(feature = "frame-profile")]
static GLYPH_PACK_REPORT: std::sync::Mutex<GlyphPackStats> =
    std::sync::Mutex::new(GlyphPackStats::new());

#[cfg(feature = "frame-profile")]
pub(super) fn record_glyph_pack_report(stats: &GlyphPackStats) {
    if glyph_pack_env_enabled()
        && let Ok(mut guard) = GLYPH_PACK_REPORT.lock()
    {
        guard.merge(stats);
    }
}

/// Frame-profile builds with `RUNE_PINNED` or `RUNE_GLYPH_PACK_STATS` set: every 60th frame,
/// prints how many instances the pinned pipelines drew and the compact gray-glyph eligibility
/// summary accumulated since the last report.
#[cfg(feature = "frame-profile")]
pub(crate) fn report_pinned() {
    static FRAMES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let frame = FRAMES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let pinned_env = std::env::var_os("RUNE_PINNED").is_some();
    let pack_env = glyph_pack_env_enabled();
    if (!pinned_env && !pack_env) || frame % 60 != 0 { return; }
    if pinned_env {
        let [whole, split] = [0, 1].map(|i| PINNED_DRAWN[i].swap(0, std::sync::atomic::Ordering::Relaxed));
        eprintln!("rune-pinned: {split} instances split into runs, {whole} drawn unsplit (frame {frame})");
    }
    if pack_env && let Ok(mut guard) = GLYPH_PACK_REPORT.lock() {
        let snap = std::mem::take(&mut *guard);
        if snap.emitted_draws > 0 || snap.actual_upload_spans > 0 {
            eprintln!("rune-glyph-pack (frame {frame}): {}", snap.format_summary());
        }
    }
}
