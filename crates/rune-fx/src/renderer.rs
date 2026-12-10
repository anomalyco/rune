//! FxRenderer: one pipeline per effect family (built at first draw, `pipes`), one storage buffer of
//! instances, one of motion poses. `prepare` uploads and culls; `draw_layer` / `draw_all` encode
//! into the caller's render pass (target must not be the backdrop texture).

use crate::*;
use crate::binds::BindSet;
use crate::pipes::{Passes, Pipes, blend_index};
use wgpu::util::DeviceExt;

#[path = "renderer_prepare.rs"]
mod prepare;

/// Everything one frame of effects needs.
pub struct FxFrame<'a> {
    pub viewport: [u32; 2],
    /// Device px per pt.
    pub scale: f32,
    pub layers: &'a [FxLayer],
    /// The target's content beneath the layers (for distortion and glass). Must not be the render
    /// target. Samples are linear by default (including hardware-decoded `*Srgb` views).
    /// For sRGB-encoded premultiplied samples, use `prepare_with_slots` with
    /// `FxSlot::backdrop_srgb(true)`. A frame prepared with `None` instead defaults per-slot
    /// copies (`set_layer_backdrop` / `blur_backdrop`) to the frame's blend encoding, matching
    /// `EffectSite::backdrop`, including `Rgba16Float` isolated layers.
    pub backdrop: Option<&'a wgpu::TextureView>,
    /// Source textures layers refer to by `Source::slot` (mask pyramids, node layers).
    pub sources: &'a [&'a wgpu::TextureView],
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FxStats {
    pub drawn: u32,
    pub culled_idle: u32,
    pub culled_offscreen: u32,
    /// Covered device pixels across drawn quads.
    pub pixels: u64,
    pub needs_backdrop: bool,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct FxOptions {
    /// Add TPDF dither in the effect shaders (set for 8-bit targets; leave off for 16f targets
    /// that dither once at the final resolve).
    pub dither: bool,
}

#[derive(Clone, Copy)]
struct Prepared {
    kind: usize,
    instance: u32,
    bind: usize,
    /// Drawn quad, device px (x0, y0, x1, y1).
    bounds: [f32; 4],
    /// Frosted lens: blur sigma in device px (0 = no backdrop blur).
    blur_px: f32,
    needs_backdrop: bool,
    backdrop_srgb: bool,
    blend: FxBlend,
}

/// Backdrop blur pyramid: half-resolution mip chains for the dual-filter down and up passes.
struct BlurPyramid {
    size: [u32; 2],
    down: Vec<wgpu::TextureView>,
    up: Vec<wgpu::TextureView>,
    /// Up chain level 0 (half resolution): what a frosted lens samples.
    result: wgpu::TextureView,
    /// Down pass into mip m + 1 (from mip m); the pass into mip 0 reads the backdrop.
    down_binds: Vec<wgpu::BindGroup>,
    /// Up pass into mip m from down mip m + 1 (the coarsest level used) or from up mip m + 1.
    up_binds: Vec<(wgpu::BindGroup, Option<wgpu::BindGroup>)>,
}

const BLUR_MIPS: u32 = 6;
/// Bounded per-frame uniform pool for backdrop blur crossfade weights: slot `0` holds constant
/// `1.0f32` permanently, and slots `1..BLUR_SLOTS` hold up to 255 distinct fractional weights
/// (64 KiB total at 256 B dynamic uniform alignment).
pub(crate) const BLUR_SLOTS: usize = 256;

/// Resolve the dynamic uniform slot for a blur pyramid's crossfade weight `frac`.
/// Slot `0` permanently holds `1.0f32`; slots `1..BLUR_SLOTS` hold distinct fractional weights
/// for the current frame. Returns `Some((slot, needs_upload))`, or `None` once the bounded pool
/// is full.
pub(crate) fn alloc_blur_weight(weights: &mut Vec<u32>, frac: f32) -> Option<(usize, bool)> {
    let bits = if frac == 0.0 { 0.0f32.to_bits() } else { frac.to_bits() };
    if bits == 1.0f32.to_bits() {
        return Some((0, false));
    }
    if let Some(at) = weights.iter().position(|&b| b == bits) {
        return Some((at + 1, false));
    }
    let slot = weights.len() + 1;
    if slot >= BLUR_SLOTS {
        return None;
    }
    weights.push(bits);
    Some((slot, true))
}

/// The load op for blur pyramid attachment `attachment` (bit 0.. down mips, 16.. up mips):
/// cleared at its first pass of a frame, so a tiled GPU never reads back a stale level, and
/// loaded after, so a frame that blurs several layers before drawing them keeps the regions
/// earlier ones wrote. Each pass is scissored to its layer, and reads only that region.
pub(crate) fn blur_load(cleared: &mut u32, attachment: u32) -> wgpu::LoadOp<wgpu::Color> {
    let bit = 1 << attachment;
    if *cleared & bit != 0 {
        return wgpu::LoadOp::Load;
    }
    *cleared |= bit;
    wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT)
}

/// Group 1's resources: backdrop, source and blurred backdrop views, and the backdrop encoding.
pub(crate) type Fx1Key = ([wgpu::TextureView; 3], usize);

/// The index of a group binding `views` and encoding `enc`, made only when no group of this or last frame does.
pub(crate) fn fx1(
    binds: &mut BindSet<Fx1Key>,
    device: &wgpu::Device,
    bgl: &wgpu::BindGroupLayout,
    sampler: &wgpu::Sampler,
    encoding: &[wgpu::Buffer; 4],
    views: [&wgpu::TextureView; 3],
    enc: usize,
) -> usize {
    let is = |(v, e): &Fx1Key| *e == enc && v[0] == *views[0] && v[1] == *views[1] && v[2] == *views[2];
    binds.find(is, || {
        let bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("fx1"),
            layout: bgl,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(views[0]) },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(views[1]) },
                wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::Sampler(sampler) },
                wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::TextureView(views[2]) },
                wgpu::BindGroupEntry { binding: 4, resource: encoding[enc].as_entire_binding() },
            ],
        });
        ((views.map(Clone::clone), enc), bg)
    })
}

/// A blur pass's inputs; the uniform slot is a dynamic offset.
fn blur_bind(device: &wgpu::Device, bgl: &wgpu::BindGroupLayout, src: &wgpu::TextureView, fine: &wgpu::TextureView, sampler: &wgpu::Sampler, uniforms: &wgpu::Buffer) -> wgpu::BindGroup {
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("fx blur"),
        layout: bgl,
        entries: &[
            wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(src) },
            wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(fine) },
            wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::Sampler(sampler) },
            wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding { buffer: uniforms, offset: 0, size: wgpu::BufferSize::new(16) }) },
        ],
    })
}

impl BlurPyramid {
    fn new(device: &wgpu::Device, viewport: [u32; 2], bgl: &wgpu::BindGroupLayout, dummy: &wgpu::TextureView, sampler: &wgpu::Sampler, uniforms: &wgpu::Buffer) -> BlurPyramid {
        let size = [viewport[0].div_ceil(2).max(1), viewport[1].div_ceil(2).max(1)];
        let mips = BLUR_MIPS.min(32 - size[0].max(size[1]).leading_zeros());
        let make = |label| {
            let t = device.create_texture(&wgpu::TextureDescriptor {
                label: Some(label),
                size: wgpu::Extent3d { width: size[0], height: size[1], depth_or_array_layers: 1 },
                mip_level_count: mips,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba16Float,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            });
            (0..mips)
                .map(|m| t.create_view(&wgpu::TextureViewDescriptor { base_mip_level: m, mip_level_count: Some(1), ..Default::default() }))
                .collect::<Vec<_>>()
        };
        let down = make("fx blur down");
        let up = make("fx blur up");
        let result = up[0].clone();
        let bind = |src, fine| blur_bind(device, bgl, src, fine, sampler, uniforms);
        let m = down.len();
        let down_binds = (1..m).map(|k| bind(&down[k - 1], dummy)).collect();
        let up_binds = (0..m - 1).map(|k| (bind(&down[k + 1], &down[k]), (k + 2 < m).then(|| bind(&up[k + 1], &down[k])))).collect();
        BlurPyramid { size: viewport, down, up, result, down_binds, up_binds }
    }
}

pub struct FxRenderer {
    /// The effect pipelines for the frame target's `format` and those `add_format` adds.
    pipes: Pipes,
    format: wgpu::TextureFormat,
    srgb: Option<bool>,
    bgl0: wgpu::BindGroupLayout,
    bgl1: wgpu::BindGroupLayout,
    backdrop_encoding: [wgpu::Buffer; 4],
    bg0: Option<wgpu::BindGroup>,
    globals: wgpu::Buffer,
    insts: rune_staging::GrowBuffer,
    xforms: rune_staging::GrowBuffer,
    sampler: wgpu::Sampler,
    dummy: wgpu::TextureView,
    binds: BindSet<Fx1Key>,
    /// The blur pyramid's first pass per backdrop.
    blur_binds: BindSet<wgpu::TextureView>,
    prepared: Vec<Option<Prepared>>,
    scratch: Vec<InstRaw>,
    scratch_xf: Vec<[f32; 4]>,
    /// The mask pyramid's downsampler, built by the first `build_mips`.
    mip: Passes<1>,
    mip_bgl: wgpu::BindGroupLayout,
    /// Made by a frame with a frosted layer, freed by the next frame without one.
    blur: Option<BlurPyramid>,
    /// Pyramid attachments already cleared this frame (`blur_load`).
    blur_cleared: u32,
    /// The backdrop blur's down and up passes, built by the first frame with a frosted layer.
    blur_passes: Passes<2>,
    blur_bgl: wgpu::BindGroupLayout,
    blur_uniforms: wgpu::Buffer,
    /// Fractional crossfade weights uploaded to slots `1..=len` this frame (bounded by `BLUR_SLOTS - 1`).
    blur_weights: Vec<u32>,
    viewport: [u32; 2],
    opts: FxOptions,
    pipeline_cache: Option<wgpu::PipelineCache>,
    sims: Option<crate::sim::Sims>,
    sims_compiled: usize,
    fire_sim_sync_warmup: bool,
    /// Upload staging, made by the first `prepare`, and the globals it last wrote.
    staging: Option<(rune_staging::Staging, Globals)>,
    /// Packed explicit scroll-fade stops (`rune::Runtime::fade_stops`) uploaded into `backdrop_encoding.zw`.
    fade_stops: [f32; 2],
    uploaded_fade_stops: [f32; 2],
}

const INST_SIZE: usize = std::mem::size_of::<InstRaw>();

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, bytemuck::Pod, bytemuck::Zeroable)]
pub(crate) struct Globals {
    pub viewport: [f32; 2],
    pub dither: f32,
    pub srgb: f32,
}

const _: () = {
    assert!(std::mem::size_of::<Globals>() == 16);
    assert!(std::mem::offset_of!(Globals, viewport) == 0);
    assert!(std::mem::offset_of!(Globals, dither) == 8);
    assert!(std::mem::offset_of!(Globals, srgb) == 12);
};

/// Panics for a device with fewer than `FRAGMENT_STORAGE_BUFFERS` storage buffers per stage: the
/// cold, outlined tail of [`FxRenderer::with_pipeline_cache`].
#[cold]
#[inline(never)]
#[track_caller]
fn storage_buffers_unsupported(allowed: u32) -> ! {
    panic!("{}", FxUnsupported::StorageBuffers { needed: crate::support::FRAGMENT_STORAGE_BUFFERS, allowed })
}

impl FxRenderer {
    /// Whether rune-fx can draw on this adapter and device. Effects read storage buffers in vertex
    /// and fragment shaders, which WebGL2 and some downlevel adapters lack; skip effects when this
    /// is an error instead of calling `new`.
    pub fn supported(adapter: &wgpu::Adapter, device: &wgpu::Device) -> Result<(), FxUnsupported> {
        fx_support(&adapter.get_downlevel_capabilities(), &device.limits())
    }

    /// Panics if the device allows fewer storage buffers per shader stage than rune-fx binds (as on
    /// WebGL2). Check `FxRenderer::supported` first on devices that may lack them.
    pub fn new(device: &wgpu::Device, format: wgpu::TextureFormat, opts: FxOptions) -> FxRenderer {
        Self::with_pipeline_cache(device, format, opts, None)
    }

    /// Like [`Self::new`], passing an optional `wgpu::PipelineCache` to lazily compiled effect,
    /// mask-pyramid, backdrop-blur, and fire-simulation pipelines on `device`.
    ///
    /// Passing `None` behaves identically to [`Self::new`]. Pass `None` when `device` was created
    /// without `wgpu::Features::PIPELINE_CACHE`.
    ///
    /// When sharing a host-managed persistent cache (such as `rune::compose::Frame::pipeline_cache`
    /// or `rune::render::Gpu::pipeline_cache`), compare [`Self::compiled_pipeline_count`] across
    /// frames and notify/flush the host cache whenever the count grows.
    pub fn with_pipeline_cache(
        device: &wgpu::Device,
        format: wgpu::TextureFormat,
        opts: FxOptions,
        pipeline_cache: Option<&wgpu::PipelineCache>,
    ) -> FxRenderer {
        let pipeline_cache = pipeline_cache.cloned();
        let allowed = device.limits().max_storage_buffers_per_shader_stage;
        if allowed < crate::support::FRAGMENT_STORAGE_BUFFERS {
            storage_buffers_unsupported(allowed);
        }
        let entry = |binding, visibility, ty| wgpu::BindGroupLayoutEntry { binding, visibility, ty, count: None };
        let vf = wgpu::ShaderStages::VERTEX_FRAGMENT;
        let fr = wgpu::ShaderStages::FRAGMENT;
        let storage = wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Storage { read_only: true },
            has_dynamic_offset: false,
            min_binding_size: None,
        };
        let bgl0 = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("fx0"),
            entries: &[
                entry(
                    0,
                    vf,
                    wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                ),
                entry(1, vf, storage),
                entry(2, fr, storage),
            ],
        });
        let tex = wgpu::BindingType::Texture {
            sample_type: wgpu::TextureSampleType::Float { filterable: true },
            view_dimension: wgpu::TextureViewDimension::D2,
            multisampled: false,
        };
        let bgl1 = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("fx1"),
            entries: &[
                entry(0, fr, tex),
                entry(1, fr, tex),
                entry(2, fr, wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering)),
                entry(3, fr, tex),
                entry(4, fr, wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: wgpu::BufferSize::new(16) }),
            ],
        });
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("fx"),
            bind_group_layouts: &[Some(&bgl0), Some(&bgl1)],
            immediate_size: 0,
        });
        let backdrop_encoding = [(0.0f32, 0.0f32), (1.0, 0.0), (0.0, 1.0), (1.0, 1.0)].map(|(encoded, present)| {
            device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("fx backdrop encoding"),
                contents: bytemuck::cast_slice(&[encoded, present, 0.0, 0.0]),
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            })
        });
        let pipes = Pipes::new(device, layout, format, pipeline_cache.clone());
        let globals = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("fx globals"),
            size: std::mem::size_of::<Globals>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("fx linear"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            address_mode_w: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::MipmapFilterMode::Linear,
            ..Default::default()
        });
        let dummy = device
            .create_texture(&wgpu::TextureDescriptor {
                label: Some("fx dummy"),
                size: wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8Unorm,
                usage: wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            })
            .create_view(&Default::default());

        // Mask pyramid downsampler (Rgba16Float levels).
        let mip_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("fx mip"),
            entries: &[entry(0, fr, tex), entry(1, fr, wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering))],
        });
        let mip_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("fx mip"),
            bind_group_layouts: &[Some(&mip_bgl)],
            immediate_size: 0,
        });
        let mip = Passes::new(device, mip_layout, "fx mip", include_str!("shaders/mip.wgsl"), ["fs"], MaskPyramid::FORMAT, pipeline_cache.clone());

        // Backdrop blur pyramid (frosted glass).
        let blur_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("fx blur"),
            entries: &[
                entry(0, fr, tex),
                entry(1, fr, tex),
                entry(2, fr, wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering)),
                entry(3, fr, wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: true, min_binding_size: wgpu::BufferSize::new(16) }),
            ],
        });
        let blur_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("fx blur"),
            bind_group_layouts: &[Some(&blur_bgl)],
            immediate_size: 0,
        });
        let blur_passes = Passes::new(device, blur_layout, "fx blur", include_str!("shaders/blur.wgsl"), ["fs_down", "fs_up"], wgpu::TextureFormat::Rgba16Float, pipeline_cache.clone());
        let blur_uniforms = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("fx blur params"),
            size: (BLUR_SLOTS * 256) as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: true,
        });
        // Slot 0 permanently holds 1.0f32 for every pass that does not crossfade levels.
        if let Ok(mut range) = blur_uniforms.slice(..16).get_mapped_range_mut() {
            range.copy_from_slice(bytemuck::cast_slice(&[1.0f32, 0.0, 0.0, 0.0]));
        }
        blur_uniforms.unmap();

        let storage_usage = wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST;
        FxRenderer {
            pipes,
            format,
            srgb: None,
            bgl0,
            bgl1,
            backdrop_encoding,
            bg0: None,
            globals,
            insts: rune_staging::GrowBuffer::new(device, "fx insts", storage_usage, INST_SIZE, 64, 256),
            xforms: rune_staging::GrowBuffer::new(device, "fx xforms", storage_usage, 16, 4096, 256),
            sampler,
            dummy,
            binds: BindSet::new(),
            blur_binds: BindSet::new(),
            prepared: Vec::new(),
            scratch: Vec::new(),
            scratch_xf: Vec::new(),
            mip,
            mip_bgl,
            blur: None,
            blur_cleared: 0,
            blur_passes,
            blur_bgl,
            blur_uniforms,
            blur_weights: Vec::new(),
            viewport: [0, 0],
            opts,
            pipeline_cache,
            sims: None,
            sims_compiled: 0,
            fire_sim_sync_warmup: false,
            staging: None,
            fade_stops: [0.0; 2],
            uploaded_fade_stops: [0.0; 2],
        }
    }

    /// The optional `wgpu::PipelineCache` passed to [`Self::with_pipeline_cache`], if any.
    pub fn pipeline_cache(&self) -> Option<&wgpu::PipelineCache> {
        self.pipeline_cache.as_ref()
    }

    /// Monotonic count of pipelines built by this renderer across effect families, mask-pyramid
    /// passes, backdrop-blur passes, and fire-simulation compute shaders.
    ///
    /// Compare across frames to detect lazy pipeline compilation and mark or flush a shared
    /// `wgpu::PipelineCache`.
    pub fn compiled_pipeline_count(&self) -> usize {
        self.pipes.built() + self.mip.built() + self.blur_passes.built() + self.sims_compiled
    }

    /// Lets this renderer draw into targets of another format too, so one renderer serves a
    /// window target and the `Rgba16Float` target of an isolated layer alike (`draw_layer_in`).
    /// Each effect's pipeline for it is built the first time a layer draws into it.
    pub fn add_format(&mut self, _device: &wgpu::Device, format: wgpu::TextureFormat) {
        self.pipes.add(format);
    }

    /// Builds every pipeline: each effect's for every format added so far, the mask pyramid's
    /// and the backdrop blur's. For the test that checks they're all precompiled.
    #[doc(hidden)]
    pub fn build_every_pipeline(&self) {
        self.pipes.warm_all();
        self.mip.get();
        self.blur_passes.get();
    }

    /// Whether the backdrop blur pyramid is allocated. For tests.
    #[doc(hidden)]
    pub fn has_blur_pyramid(&self) -> bool {
        self.blur.is_some()
    }

    /// The upload staging's counters; `None` before the first `prepare`. For tests.
    #[doc(hidden)]
    pub fn upload_stats(&self) -> Option<rune_staging::Stats> {
        self.staging.as_ref().map(|(s, _)| s.stats())
    }

    /// How many effect pipelines are built so far, across formats. For tests.
    #[doc(hidden)]
    pub fn built_pipelines(&self) -> usize {
        self.pipes.built()
    }

    /// Match the frame's blend mode (`rune::Frame::srgb_blend`): when true, the premultiplied
    /// output is sRGB-encoded for a non-sRGB target. Per-slot copies default to that same
    /// encoding when prepared without `FxFrame::backdrop`; explicit frame inputs retain their
    /// linear-samples contract. `FxSlot::backdrop_srgb` overrides either convention.
    /// Takes effect at the next `prepare`.
    pub fn set_srgb_blend(&mut self, on: bool) {
        self.srgb = Some(on);
    }

    /// Match the frame's explicit scroll-fade stop curve (`rune::Frame::fade_stops` /
    /// `rune::render::EffectSite::fade_stops`) so effect slots inside a stops-faded scroller
    /// fade along the same piecewise-linear curve as surrounding content. Takes effect at the next
    /// `prepare`.
    pub fn set_fade_stops(&mut self, stops: [f32; 2]) {
        self.fade_stops = stops;
    }

    fn set_format(&mut self, format: wgpu::TextureFormat) {
        self.pipes.add(format);
        self.format = format;
    }

    /// Simulate fire and smoke (styles `Top` and `Heat`) as small fluid grids instead of noise.
    /// Off by default; when on, call `simulate` every frame after `prepare` and before drawing.
    pub fn set_fire_sim(&mut self, device: &wgpu::Device, on: bool) {
        match (on, self.sims.is_some()) {
            (true, false) => {
                self.sims = Some(crate::sim::Sims::new(device, self.pipeline_cache.as_ref(), self.fire_sim_sync_warmup));
                self.sims_compiled += crate::sim::PIPELINE_COUNT;
            }
            (false, true) => self.sims = None,
            _ => {}
        }
    }

    /// Run all 72 fire-simulation warmup steps synchronously in one frame when `sync` is true.
    /// Defaults to `false` (amortized at 6 steps/frame across 12 frames). Enable for deterministic
    /// single-frame headless/snapshot captures. Persists across `set_fire_sim` toggles.
    pub fn set_fire_sim_sync_warmup(&mut self, sync: bool) {
        self.fire_sim_sync_warmup = sync;
        if let Some(sims) = self.sims.as_mut() {
            sims.set_sync_warmup(sync);
        }
    }

    /// Whether synchronous single-frame fire-simulation warmup is enabled.
    pub fn fire_sim_sync_warmup(&self) -> bool {
        self.fire_sim_sync_warmup
    }

    /// Whether any active simulated fire grid still has warmup steps remaining.
    pub fn fire_sim_warming_up(&self) -> bool {
        self.sims.as_ref().is_some_and(crate::sim::Sims::warming_up)
    }

    /// Whether `simulate` has steps to record this frame (false when every fire is frozen or culled).
    pub fn simulate_pending(&self) -> bool {
        self.sims.as_ref().is_some_and(|s| s.pending())
    }

    /// Record this frame's fire simulation steps (fixed 1/60 s steps) as one compute pass. Call
    /// after `prepare`, outside any render pass, before drawing the fire layers. Returns false and
    /// records nothing when no step is due.
    pub fn simulate(&mut self, queue: &wgpu::Queue, encoder: &mut wgpu::CommandEncoder, timestamps: Option<wgpu::ComputePassTimestampWrites<'_>>) -> bool {
        self.sims.as_mut().is_some_and(|s| s.record(self.staging.as_ref().map(|(s, _)| s), queue, encoder, timestamps))
    }

    /// The group-1 bind group `layer` was prepared with; `None` when it was culled. For tests.
    #[doc(hidden)]
    pub fn layer_bind_group(&self, layer: usize) -> Option<&wgpu::BindGroup> {
        let p = self.prepared.get(layer).copied().flatten()?;
        Some(self.binds.get(p.bind))
    }

    /// Draw one prepared layer (no-op when it was culled).
    pub fn draw_layer(&self, pass: &mut wgpu::RenderPass<'_>, layer: usize) {
        self.draw_layer_in(pass, self.format, [0.0; 2], layer);
    }

    /// `draw_layer` into a pass whose target has `format` (the renderer's own, or one from
    /// `add_format`) and whose top-left pixel sits at `origin` in window device pixels: zero for
    /// the frame target, `rune::render::EffectSite::origin` inside an isolated layer. Effects are
    /// shaded in window coordinates; the viewport is shifted so they land in that target, so they
    /// take the layer's opacity, blur and clip when it composites. Resets the viewport after.
    pub fn draw_layer_in(&self, pass: &mut wgpu::RenderPass<'_>, format: wgpu::TextureFormat, origin: [f32; 2], layer: usize) {
        let Some(Some(p)) = self.prepared.get(layer) else { return };
        let target = self.pipes.target(format).expect("FxRenderer::add_format first");
        let shifted = origin != [0.0; 2];
        if shifted {
            pass.set_viewport(-origin[0], -origin[1], self.viewport[0] as f32, self.viewport[1] as f32, 0.0, 1.0);
        }
        pass.set_pipeline(self.pipes.get(target, p.kind, blend_index(p.blend)));
        pass.set_bind_group(0, self.bg0.as_ref().unwrap(), &[]);
        pass.set_bind_group(1, self.binds.get(p.bind), &[]);
        pass.draw(0..4, p.instance..p.instance + 1);
        if shifted {
            pass.set_viewport(0.0, 0.0, self.viewport[0] as f32, self.viewport[1] as f32, 0.0, 1.0);
        }
    }

    /// Draw every prepared layer with `place` in order.
    pub fn draw_all(&self, pass: &mut wgpu::RenderPass<'_>, layers: &[FxLayer], place: Option<Place>) {
        for (i, l) in layers.iter().enumerate() {
            if place.is_none_or(|p| p == l.place) {
                self.draw_layer(pass, i);
            }
        }
    }

    /// Bind a per-slot `backdrop` (`EffectSite::backdrop`) to `layer`. `blur_backdrop` calls this
    /// automatically, so call it directly only when drawing a backdrop layer without `blur_backdrop`.
    /// Uses the encoding chosen at `prepare` (`FxSlot::backdrop_srgb`); when prepared without
    /// a frame backdrop, the default expects `EffectSite::backdrop` in the pass's own format.
    pub fn set_layer_backdrop(&mut self, device: &wgpu::Device, backdrop: &wgpu::TextureView, layer: usize) {
        let Some(Some(p)) = self.prepared.get(layer).copied() else { return };
        if !p.needs_backdrop { return; }
        let blurred = if p.blur_px > 0.0 {
            self.blur.as_ref().map_or(&self.dummy, |b| &b.result)
        } else {
            &self.dummy
        };
        let enc = 2 | usize::from(p.backdrop_srgb);
        let bind = fx1(&mut self.binds, device, &self.bgl1, &self.sampler, &self.backdrop_encoding, [backdrop, &self.dummy, blurred], enc);
        self.prepared[layer].as_mut().unwrap().bind = bind;
    }

    /// Bind `backdrop` to `layer` and blur it for frosted glass (`LensParams::frost` or
    /// `FlutedGlassParams::frost` above 0), scissored to the layer.
    ///
    /// Call it after copying the backdrop for layer `layer` (for instance from the `EffectPhase::Backdrop`
    /// callback of `Renderer::draw_with_backdrop` / `Renderer::encode_layers_with_backdrop` with
    /// `EffectSite::backdrop`) and before drawing that layer, outside any render pass. Returns
    /// false (after still binding `backdrop` when the layer reads it) for non-frosted layers,
    /// viewports too small to form a pyramid, or once a frame exceeds 255 distinct fractional blur
    /// weights (same-weight and exact-mip layers share slots); a frosted lens drawn without it
    /// falls back to a small in-shader blur.
    pub fn blur_backdrop(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, encoder: &mut wgpu::CommandEncoder, backdrop: &wgpu::TextureView, layer: usize) -> bool {
        let staging = self.staging(device, queue);
        self.set_layer_backdrop(device, backdrop, layer);
        let Some(Some(p)) = self.prepared.get(layer) else { return false };
        let (Some(pyr), true) = (self.blur.as_ref(), p.blur_px > 0.0) else { return false };
        let mips = pyr.down.len();
        if mips < 2 {
            return false;
        }
        // Pyramid level (half-res mip) whose blur matches the sigma; the fraction crossfades levels.
        let level = (p.blur_px / 2.0).max(1.0).log2().clamp(0.0, (mips - 1) as f32);
        let n = (level.ceil() as usize).clamp(1, mips - 1);
        let frac = (level - (n - 1) as f32).clamp(0.0, 1.0);
        let Some((frac_slot, upload)) = alloc_blur_weight(&mut self.blur_weights, frac) else {
            return false;
        };
        if upload {
            staging.write_buffer(&self.blur_uniforms, (frac_slot * 256) as u64, bytemuck::cast_slice(&[frac, 0.0f32, 0.0, 0.0]));
        }
        let margin = p.blur_px * 3.0 + 8.0;
        let [vw, vh] = self.viewport;
        let region = [(p.bounds[0] - margin).max(0.0), (p.bounds[1] - margin).max(0.0), (p.bounds[2] + margin).min(vw as f32), (p.bounds[3] + margin).min(vh as f32)];
        // Tell the lens shader the pyramid is ready (xf.x), and how much of it to use (xf.y).
        let xf = [1.0f32, (p.blur_px / 3.0).min(1.0), 0.0, 0.0];
        let off = p.instance as usize * INST_SIZE + std::mem::offset_of!(InstRaw, xf);
        staging.write_buffer(self.insts.buffer(), off as u64, bytemuck::cast_slice(&xf));
        staging.flush(encoder);
        let scissor = |m: usize| {
            let k = (2u32 << m) as f32;
            let w = (vw.div_ceil(2) >> m).max(1);
            let h = (vh.div_ceil(2) >> m).max(1);
            let x0 = ((region[0] / k).floor() as u32).saturating_sub(2).min(w - 1);
            let y0 = ((region[1] / k).floor() as u32).saturating_sub(2).min(h - 1);
            let x1 = ((region[2] / k).ceil() as u32 + 2).min(w);
            let y1 = ((region[3] / k).ceil() as u32 + 2).min(h);
            (x0, y0, x1.max(x0 + 1) - x0, y1.max(y0 + 1) - y0)
        };
        let first = self.blur_binds.find(|k| k == backdrop, || {
            (backdrop.clone(), blur_bind(device, &self.blur_bgl, backdrop, &self.dummy, &self.sampler, &self.blur_uniforms))
        });
        let first = self.blur_binds.get(first);
        let cleared = &mut self.blur_cleared;
        let mut run = |pipe: &wgpu::RenderPipeline, dst: &wgpu::TextureView, bg: &wgpu::BindGroup, slot: usize, m: usize, attachment: u32| {
            let load = blur_load(cleared, attachment);
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("fx blur"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: dst,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations { load, store: wgpu::StoreOp::Store },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            let (x, y, w, h) = scissor(m);
            pass.set_scissor_rect(x, y, w, h);
            pass.set_pipeline(pipe);
            pass.set_bind_group(0, bg, &[(slot * 256) as u32]);
            pass.draw(0..3, 0..1);
        };
        let [blur_down, blur_up] = self.blur_passes.get();
        for m in 0..=n {
            let bg = if m == 0 { first } else { &pyr.down_binds[m - 1] };
            run(blur_down, &pyr.down[m], bg, 0, m, m as u32);
        }
        for m in (0..n).rev() {
            let (from_down, from_up) = &pyr.up_binds[m];
            let bg = if m + 1 == n { from_down } else { from_up.as_ref().unwrap() };
            let slot = if m + 1 == n { frac_slot } else { 0 };
            run(blur_up, &pyr.up[m], bg, slot, m, 16 + m as u32);
        }
        true
    }

    /// Fill mips 1.. of a mask pyramid from its level 0 (render the mask into `pyramid.level(0)` first).
    pub fn build_mips(&self, device: &wgpu::Device, encoder: &mut wgpu::CommandEncoder, pyramid: &MaskPyramid) {
        let binds = pyramid.binds.get_or_init(|| {
            (1..pyramid.mips)
                .map(|lvl| {
                    device.create_bind_group(&wgpu::BindGroupDescriptor {
                        label: Some("fx mip"),
                        layout: &self.mip_bgl,
                        entries: &[
                            wgpu::BindGroupEntry {
                                binding: 0,
                                resource: wgpu::BindingResource::TextureView(&pyramid.levels[(lvl - 1) as usize]),
                            },
                            wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(&self.sampler) },
                        ],
                    })
                })
                .collect()
        });
        let [mip] = self.mip.get();
        for (lvl, bg) in (1..pyramid.mips).zip(binds) {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("fx mip"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &pyramid.levels[lvl as usize],
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT), store: wgpu::StoreOp::Store },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_pipeline(mip);
            pass.set_bind_group(0, bg, &[]);
            pass.draw(0..3, 0..1);
        }
    }
}

/// A mask (text, icon) and its blur pyramid, for `GlowStyle::Mask` and mask shimmer.
pub struct MaskPyramid {
    pub texture: wgpu::Texture,
    /// All mips: bind this as the layer source.
    pub view: wgpu::TextureView,
    /// One view per mip level (level 0 is the render target for the mask itself).
    pub levels: Vec<wgpu::TextureView>,
    pub mips: u32,
    pub size: [u32; 2],
    binds: std::sync::OnceLock<Vec<wgpu::BindGroup>>,
}

impl MaskPyramid {
    pub const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba16Float;

    pub fn new(device: &wgpu::Device, width: u32, height: u32) -> MaskPyramid {
        let mips = (32 - width.max(height).leading_zeros()).clamp(1, 7);
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("fx mask pyramid"),
            size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
            mip_level_count: mips,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: Self::FORMAT,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        let view = texture.create_view(&Default::default());
        let levels = (0..mips)
            .map(|m| {
                texture.create_view(&wgpu::TextureViewDescriptor {
                    base_mip_level: m,
                    mip_level_count: Some(1),
                    ..Default::default()
                })
            })
            .collect();
        MaskPyramid { texture, view, levels, mips, size: [width, height], binds: std::sync::OnceLock::new() }
    }
}
