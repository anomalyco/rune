//! FxRenderer: one pipeline per effect family (built at first draw, `pipes`), one storage buffer of
//! instances, one of motion poses. `prepare` uploads and culls; `draw_layer` / `draw_all` encode
//! into the caller's render pass (target must not be the backdrop texture).

use crate::*;
use crate::binds::BindSet;
use crate::pipes::{Passes, Pipes, blend_index};
use rune_gpu::util::DeviceExt;

#[path = "blur.rs"]
mod blur;
#[path = "renderer_prepare.rs"]
mod prepare;

use blur::{BlurPyramid, required_blur_mips};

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
    pub backdrop: Option<&'a rune_gpu::TextureView>,
    /// Source textures layers refer to by `Source::slot` (mask pyramids, node layers).
    pub sources: &'a [&'a rune_gpu::TextureView],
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

/// Bounded per-frame uniform pool for backdrop blur crossfade weights: slot `0` holds constant
/// `1.0f32` permanently, and slots `1..BLUR_SLOTS` hold up to 255 distinct fractional weights
/// (64 KiB total at 256 B dynamic uniform alignment).
pub(crate) const BLUR_SLOTS: usize = 256;
pub(crate) const BLUR_STATIC_ONE_SLOT: usize = 0;
pub(crate) const BLUR_STATIC_ZERO_SLOT: usize = 1;
/// Slot layout inside `FxRenderer::uniforms`: `0` = `Globals`, `1..5` = `backdrop_encoding[0..4]`,
/// `5` = static blur `1.0`, `6` = static blur `0.0`.
pub(super) const FX_BACKDROP_ENCODING_SLOT: u64 = 1;
pub(super) const FX_BLUR_ONE_SLOT: u64 = 5;
const FX_UNIFORM_SLOTS: u64 = 7;
pub(super) const BACKDROP_ENCODINGS: [(f32, f32); 4] = [(0.0, 0.0), (1.0, 0.0), (0.0, 1.0), (1.0, 1.0)];

/// Explicit backing state for the backdrop-blur crossfade weight uniform (`@binding(3)`).
///
/// `Static` borrows the pre-populated `[1.0, 0.0]` slots (`FX_BLUR_ONE_SLOT..`) inside
/// `FxRenderer::uniforms` with no separate GPU buffer; the `BLUR_SLOTS` dynamic pool (`64 KiB` at
/// `256 B` alignment) is deferred until a fractional crossfade (`frac ∉ {0.0, 1.0}`) actually
/// draws. `Unallocated` tracks renderers before their first surviving frosted layer.
pub(super) enum BlurUniforms {
    Unallocated,
    Static,
    Pool(rune_gpu::Buffer),
}

impl BlurUniforms {
    #[inline]
    pub(super) const fn is_pool(&self) -> bool {
        matches!(self, Self::Pool(_))
    }

    #[inline]
    pub(super) fn binding<'a>(&'a self, slab: &'a rune_gpu::Buffer, u_stride: u64) -> (&'a rune_gpu::Buffer, u64) {
        match self {
            Self::Pool(buf) => (buf, 0),
            Self::Unallocated | Self::Static => (slab, FX_BLUR_ONE_SLOT * u_stride),
        }
    }

    /// Marks the blur uniform path active on `slab`'s static `[1.0, 0.0]` slots without allocating
    /// a separate buffer or downgrading an already-allocated dynamic pool.
    pub(super) fn ensure_static<'a>(&'a mut self, slab: &'a rune_gpu::Buffer, u_stride: u64) -> (&'a rune_gpu::Buffer, u64) {
        if matches!(self, Self::Unallocated) {
            *self = Self::Static;
        }
        self.binding(slab, u_stride)
    }

    /// Promotes to the `BLUR_SLOTS` dynamic uniform pool (`64 KiB` at `256 B` alignment) on first
    /// fractional crossfade. Returns `true` when newly allocated and blur bind groups must rebind.
    pub(super) fn ensure_pool(&mut self, device: &rune_gpu::Device, u_stride: u64) -> bool {
        if self.is_pool() {
            return false;
        }
        let buf = device.create_buffer(&rune_gpu::BufferDescriptor {
            label: Some("fx blur params"),
            size: BLUR_SLOTS as u64 * u_stride,
            usage: rune_gpu::BufferUsages::UNIFORM | rune_gpu::BufferUsages::COPY_DST,
            mapped_at_creation: true,
        });
        // Slot 0 permanently holds 1.0f32 for every pass that does not crossfade levels.
        if let Ok(mut range) = buf.slice(..16).get_mapped_range_mut() {
            range.copy_from_slice(bytemuck::cast_slice(&[1.0f32, 0.0, 0.0, 0.0]));
        }
        buf.unmap();
        *self = Self::Pool(buf);
        true
    }
}

/// Pure transition decision for choosing a blur uniform slot before touching the GPU.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct BlurWeightPlan {
    pub(crate) slot: usize,
    pub(crate) upload: bool,
    pub(crate) promote_pool: bool,
}

pub(crate) fn plan_blur_weight(
    has_pool: bool,
    weights: &mut Vec<u32>,
    frac: f32,
) -> Option<BlurWeightPlan> {
    let is_fractional = frac != 0.0 && frac != 1.0;
    if has_pool || is_fractional {
        let (slot, upload) = alloc_blur_weight(weights, frac)?;
        Some(BlurWeightPlan { slot, upload, promote_pool: !has_pool })
    } else if frac == 0.0 {
        Some(BlurWeightPlan { slot: BLUR_STATIC_ZERO_SLOT, upload: false, promote_pool: false })
    } else {
        Some(BlurWeightPlan { slot: BLUR_STATIC_ONE_SLOT, upload: false, promote_pool: false })
    }
}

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
pub(crate) fn blur_load(cleared: &mut u32, attachment: u32) -> rune_gpu::LoadOp<rune_gpu::Color> {
    let bit = 1 << attachment;
    if *cleared & bit != 0 {
        return rune_gpu::LoadOp::Load;
    }
    *cleared |= bit;
    rune_gpu::LoadOp::Clear(rune_gpu::Color::TRANSPARENT)
}

/// Group 1's resources: backdrop, source and blurred backdrop views, and the backdrop encoding.
pub(crate) type Fx1Key = ([rune_gpu::TextureView; 3], usize);

/// The index of a group binding `views` and encoding `enc`, made only when no group of this or last frame does.
pub(crate) fn fx1(
    binds: &mut BindSet<Fx1Key>,
    device: &rune_gpu::Device,
    bgl: &rune_gpu::BindGroupLayout,
    sampler: &rune_gpu::Sampler,
    uniforms: (&rune_gpu::Buffer, u64),
    views: [&rune_gpu::TextureView; 3],
    enc: usize,
) -> usize {
    let is = |(v, e): &Fx1Key| *e == enc && v[0] == *views[0] && v[1] == *views[1] && v[2] == *views[2];
    binds.find(is, || {
        let bg = device.create_bind_group(&rune_gpu::BindGroupDescriptor {
            label: Some("fx1"),
            layout: bgl,
            entries: &[
                rune_gpu::BindGroupEntry { binding: 0, resource: rune_gpu::BindingResource::TextureView(views[0]) },
                rune_gpu::BindGroupEntry { binding: 1, resource: rune_gpu::BindingResource::TextureView(views[1]) },
                rune_gpu::BindGroupEntry { binding: 2, resource: rune_gpu::BindingResource::Sampler(sampler) },
                rune_gpu::BindGroupEntry { binding: 3, resource: rune_gpu::BindingResource::TextureView(views[2]) },
                rune_gpu::BindGroupEntry {
                    binding: 4,
                    resource: rune_gpu::BindingResource::Buffer(rune_gpu::BufferBinding {
                        buffer: uniforms.0,
                        offset: (FX_BACKDROP_ENCODING_SLOT + enc as u64) * uniforms.1,
                        size: rune_gpu::BufferSize::new(16),
                    }),
                },
            ],
        });
        ((views.map(Clone::clone), enc), bg)
    })
}

pub struct FxRenderer {
    /// The effect pipelines for the frame target's `format` and those `add_format` adds.
    pipes: Pipes,
    format: rune_gpu::TextureFormat,
    srgb: Option<bool>,
    bgl0: rune_gpu::BindGroupLayout,
    bgl1: rune_gpu::BindGroupLayout,
    uniforms: rune_gpu::Buffer,
    u_stride: u64,
    bg0: Option<rune_gpu::BindGroup>,
    insts: rune_staging::GrowBuffer,
    xforms: rune_staging::GrowBuffer,
    sampler: rune_gpu::Sampler,
    dummy: rune_gpu::TextureView,
    binds: BindSet<Fx1Key>,
    /// The blur pyramid's first pass per backdrop.
    blur_binds: BindSet<rune_gpu::TextureView>,
    prepared: Vec<Option<Prepared>>,
    scratch: Vec<[u32; 64]>,
    scratch_xf: Vec<[f32; 4]>,
    lightning: crate::cpu::LightningScratch,
    /// The mask pyramid's downsampler, built by the first `build_mips`.
    mip: Passes<1>,
    mip_bgl: rune_gpu::BindGroupLayout,
    /// Made by a frame with a surviving frosted layer (sized to its peak blur), freed by the next frame without one.
    blur: Option<BlurPyramid>,
    /// Pyramid attachments already cleared this frame (`blur_load`).
    blur_cleared: u32,
    /// The backdrop blur's down and up passes, built by the first frame with a frosted layer.
    blur_passes: Passes<2>,
    blur_bgl: rune_gpu::BindGroupLayout,
    blur_uniforms: BlurUniforms,
    /// Fractional crossfade weights uploaded to slots `1..=len` this frame (bounded by `BLUR_SLOTS - 1`).
    blur_weights: Vec<u32>,
    viewport: [u32; 2],
    opts: FxOptions,
    pipeline_cache: Option<rune_gpu::PipelineCache>,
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
const INITIAL_INSTS: usize = 64;
const XFORM_SIZE: usize = std::mem::size_of::<[f32; 4]>();
const INITIAL_XFORMS: usize = 4096;

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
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

impl Globals {
    #[inline]
    pub(crate) const fn to_floats(&self) -> [f32; 4] {
        [self.viewport[0], self.viewport[1], self.dither, self.srgb]
    }
}

/// Panics for a device with fewer than `FRAGMENT_STORAGE_BUFFERS` storage buffers per stage: the
/// cold, outlined tail of [`FxRenderer::with_pipeline_cache`].
#[cold]
#[inline(never)]
#[cfg_attr(any(debug_assertions, not(target_arch = "wasm32")), track_caller)]
fn storage_buffers_unsupported(allowed: u32) -> ! {
    panic!("{}", FxUnsupported::StorageBuffers { needed: crate::support::FRAGMENT_STORAGE_BUFFERS, allowed })
}

impl FxRenderer {
    /// Whether rune-fx can draw on this adapter and device. Effects read storage buffers in vertex
    /// and fragment shaders, which WebGL2 and some downlevel adapters lack; skip effects when this
    /// is an error instead of calling `new`.
    pub fn supported(_adapter: &rune_gpu::Adapter, device: &rune_gpu::Device) -> Result<(), FxUnsupported> {
        fx_support(&device.limits())
    }

    /// Panics if the device allows fewer storage buffers per shader stage than rune-fx binds (as on
    /// WebGL2). Check `FxRenderer::supported` first on devices that may lack them.
    pub fn new(device: &rune_gpu::Device, format: rune_gpu::TextureFormat, opts: FxOptions) -> FxRenderer {
        Self::with_pipeline_cache(device, format, opts, None)
    }

    /// Like [`Self::new`], passing an optional `rune_gpu::PipelineCache` to lazily compiled effect,
    /// mask-pyramid, backdrop-blur, and fire-simulation pipelines on `device`.
    ///
    /// Passing `None` behaves identically to [`Self::new`]. Pass `None` when `device` was created
    /// without `rune_gpu::Features::PIPELINE_CACHE`.
    ///
    /// When sharing a host-managed persistent cache (such as `rune::compose::Frame::pipeline_cache`
    /// or `rune::render::Gpu::pipeline_cache`), compare [`Self::compiled_pipeline_count`] across
    /// frames and notify/flush the host cache whenever the count grows.
    pub fn with_pipeline_cache(
        device: &rune_gpu::Device,
        format: rune_gpu::TextureFormat,
        opts: FxOptions,
        pipeline_cache: Option<&rune_gpu::PipelineCache>,
    ) -> FxRenderer {
        crate::metal::register_builtin_library();
        crate::dxbc::register_builtin_library();
        crate::spv::register_builtin_library();
        let pipeline_cache = pipeline_cache.cloned();
        let limits = device.limits();
        let allowed = limits.max_storage_buffers_per_shader_stage;
        if allowed < crate::support::FRAGMENT_STORAGE_BUFFERS {
            storage_buffers_unsupported(allowed);
        }
        let u_stride = u64::from(limits.min_uniform_buffer_offset_alignment.max(256)).next_power_of_two();
        let entry = |binding, visibility, ty| rune_gpu::BindGroupLayoutEntry { binding, visibility, ty, count: None };
        let vf = rune_gpu::ShaderStages::VERTEX_FRAGMENT;
        let fr = rune_gpu::ShaderStages::FRAGMENT;
        let storage = rune_gpu::BindingType::Buffer {
            ty: rune_gpu::BufferBindingType::Storage { read_only: true },
            has_dynamic_offset: false,
            min_binding_size: None,
        };
        let bgl0 = device.create_bind_group_layout(&rune_gpu::BindGroupLayoutDescriptor {
            label: Some("fx0"),
            entries: &[
                entry(
                    0,
                    vf,
                    rune_gpu::BindingType::Buffer {
                        ty: rune_gpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                ),
                entry(1, vf, storage),
                entry(2, fr, storage),
            ],
        });
        let tex = rune_gpu::BindingType::Texture {
            sample_type: rune_gpu::TextureSampleType::Float { filterable: true },
            view_dimension: rune_gpu::TextureViewDimension::D2,
            multisampled: false,
        };
        let bgl1 = device.create_bind_group_layout(&rune_gpu::BindGroupLayoutDescriptor {
            label: Some("fx1"),
            entries: &[
                entry(0, fr, tex),
                entry(1, fr, tex),
                entry(2, fr, rune_gpu::BindingType::Sampler(rune_gpu::SamplerBindingType::Filtering)),
                entry(3, fr, tex),
                entry(4, fr, rune_gpu::BindingType::Buffer { ty: rune_gpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: rune_gpu::BufferSize::new(16) }),
            ],
        });
        let layout = device.create_pipeline_layout(&rune_gpu::PipelineLayoutDescriptor {
            label: Some("fx"),
            bind_group_layouts: &[Some(&bgl0), Some(&bgl1)],
            immediate_size: 0,
        });
        let pipes = Pipes::new(device, layout, format, pipeline_cache.clone());
        let stride = u_stride as usize;
        let mut init = vec![0u8; FX_UNIFORM_SLOTS as usize * stride];
        for (idx, (encoded, present)) in BACKDROP_ENCODINGS.into_iter().enumerate() {
            let off = (FX_BACKDROP_ENCODING_SLOT as usize + idx) * stride;
            init[off..off + 16].copy_from_slice(bytemuck::cast_slice(&[encoded, present, 0.0, 0.0]));
        }
        let blur_one = FX_BLUR_ONE_SLOT as usize * stride;
        init[blur_one..blur_one + 16].copy_from_slice(bytemuck::cast_slice(&[1.0f32, 0.0, 0.0, 0.0]));
        let uniforms = device.create_buffer_init(&rune_gpu::util::BufferInitDescriptor {
            label: Some("fx uniforms"),
            contents: &init,
            usage: rune_gpu::BufferUsages::UNIFORM | rune_gpu::BufferUsages::COPY_DST,
        });
        let sampler = device.create_sampler(&rune_gpu::SamplerDescriptor {
            label: Some("fx linear"),
            address_mode_u: rune_gpu::AddressMode::ClampToEdge,
            address_mode_v: rune_gpu::AddressMode::ClampToEdge,
            address_mode_w: rune_gpu::AddressMode::ClampToEdge,
            mag_filter: rune_gpu::FilterMode::Linear,
            min_filter: rune_gpu::FilterMode::Linear,
            mipmap_filter: rune_gpu::MipmapFilterMode::Linear,
            ..Default::default()
        });
        let dummy = device
            .create_texture(&rune_gpu::TextureDescriptor {
                label: Some("fx dummy"),
                size: rune_gpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: rune_gpu::TextureDimension::D2,
                format: rune_gpu::TextureFormat::Rgba8Unorm,
                usage: rune_gpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            })
            .create_view(&Default::default());

        // Mask pyramid downsampler (Rgba16Float levels).
        let mip_bgl = device.create_bind_group_layout(&rune_gpu::BindGroupLayoutDescriptor {
            label: Some("fx mip"),
            entries: &[entry(0, fr, tex), entry(1, fr, rune_gpu::BindingType::Sampler(rune_gpu::SamplerBindingType::Filtering))],
        });
        let mip_layout = device.create_pipeline_layout(&rune_gpu::PipelineLayoutDescriptor {
            label: Some("fx mip"),
            bind_group_layouts: &[Some(&mip_bgl)],
            immediate_size: 0,
        });
        let mip = Passes::new(device, mip_layout, "fx mip", crate::wgsl::MIP, ["fs"], MaskPyramid::FORMAT, pipeline_cache.clone());

        // Backdrop blur pyramid (frosted glass).
        let blur_bgl = device.create_bind_group_layout(&rune_gpu::BindGroupLayoutDescriptor {
            label: Some("fx blur"),
            entries: &[
                entry(0, fr, tex),
                entry(1, fr, tex),
                entry(2, fr, rune_gpu::BindingType::Sampler(rune_gpu::SamplerBindingType::Filtering)),
                entry(3, fr, rune_gpu::BindingType::Buffer { ty: rune_gpu::BufferBindingType::Uniform, has_dynamic_offset: true, min_binding_size: rune_gpu::BufferSize::new(16) }),
            ],
        });
        let blur_layout = device.create_pipeline_layout(&rune_gpu::PipelineLayoutDescriptor {
            label: Some("fx blur"),
            bind_group_layouts: &[Some(&blur_bgl)],
            immediate_size: 0,
        });
        let blur_passes = Passes::new(device, blur_layout, "fx blur", crate::wgsl::BLUR, ["fs_down", "fs_up"], rune_gpu::TextureFormat::Rgba16Float, pipeline_cache.clone());
        let blur_uniforms = BlurUniforms::Unallocated;

        let storage_usage = rune_gpu::BufferUsages::STORAGE | rune_gpu::BufferUsages::COPY_DST;
        FxRenderer {
            pipes,
            format,
            srgb: None,
            bgl0,
            bgl1,
            uniforms,
            u_stride,
            bg0: None,
            insts: rune_staging::GrowBuffer::new(device, "fx insts", storage_usage, INST_SIZE, INITIAL_INSTS, 256),
            xforms: rune_staging::GrowBuffer::new(device, "fx xforms", storage_usage, XFORM_SIZE, INITIAL_XFORMS, 256),
            sampler,
            dummy,
            binds: BindSet::new(),
            blur_binds: BindSet::new(),
            prepared: Vec::new(),
            scratch: Vec::new(),
            scratch_xf: Vec::new(),
            lightning: crate::cpu::LightningScratch::default(),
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

    /// The optional `rune_gpu::PipelineCache` passed to [`Self::with_pipeline_cache`], if any.
    pub fn pipeline_cache(&self) -> Option<&rune_gpu::PipelineCache> {
        self.pipeline_cache.as_ref()
    }

    /// Monotonic count of pipelines built by this renderer across effect families, mask-pyramid
    /// passes, backdrop-blur passes, and fire-simulation compute shaders.
    ///
    /// Compare across frames to detect lazy pipeline compilation and mark or flush a shared
    /// `rune_gpu::PipelineCache`.
    pub fn compiled_pipeline_count(&self) -> usize {
        self.pipes.built() + self.mip.built() + self.blur_passes.built() + self.sims_compiled
    }

    /// Lets this renderer draw into targets of another format too, so one renderer serves a
    /// window target and the `Rgba16Float` target of an isolated layer alike (`draw_layer_in`).
    /// Each effect's pipeline for it is built the first time a layer draws into it.
    pub fn add_format(&mut self, _device: &rune_gpu::Device, format: rune_gpu::TextureFormat) {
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

    #[cfg(test)]
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn blur_pyramid_mips(&self) -> Option<u32> {
        self.blur.as_ref().map(BlurPyramid::mips)
    }

    #[cfg(test)]
    pub(crate) const fn has_blur_uniform_pool(&self) -> bool {
        self.blur_uniforms.is_pool()
    }

    #[cfg(test)]
    /// Whether the blur path is bound (shared slab's static slots or the lazy dynamic pool).
    pub(crate) const fn has_blur_uniform_buffer(&self) -> bool {
        !matches!(self.blur_uniforms, BlurUniforms::Unallocated)
    }

    /// GPU and CPU `(insts, xforms, scratch, scratch_xf)` capacities. For tests.
    #[doc(hidden)]
    pub fn buffer_capacities(&self) -> (usize, usize, usize, usize) {
        (self.insts.capacity(), self.xforms.capacity(), self.scratch.capacity(), self.scratch_xf.capacity())
    }

    /// The group-0 bind group (`uniforms`, `insts`, `xforms`); `None` before the first `prepare`. For tests.
    #[doc(hidden)]
    pub fn frame_bind_group(&self) -> Option<&rune_gpu::BindGroup> {
        self.bg0.as_ref()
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

    fn set_format(&mut self, format: rune_gpu::TextureFormat) {
        self.pipes.add(format);
        self.format = format;
    }

    /// Simulate fire and smoke (styles `Top` and `Heat`) as small fluid grids instead of noise.
    /// Off by default; when on, call `simulate` every frame after `prepare` and before drawing.
    pub fn set_fire_sim(&mut self, device: &rune_gpu::Device, on: bool) {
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
    pub fn simulate(&mut self, queue: &rune_gpu::Queue, encoder: &mut rune_gpu::CommandEncoder, timestamps: Option<rune_gpu::ComputePassTimestampWrites<'_>>) -> bool {
        self.sims.as_mut().is_some_and(|s| s.record(self.staging.as_ref().map(|(s, _)| s), queue, encoder, timestamps))
    }

    /// The group-1 bind group `layer` was prepared with; `None` when it was culled. For tests.
    #[doc(hidden)]
    pub fn layer_bind_group(&self, layer: usize) -> Option<&rune_gpu::BindGroup> {
        let p = self.prepared.get(layer).copied().flatten()?;
        Some(self.binds.get(p.bind))
    }

    /// Draw one prepared layer (no-op when it was culled).
    pub fn draw_layer(&self, pass: &mut rune_gpu::RenderPass<'_>, layer: usize) {
        self.draw_layer_in(pass, self.format, [0.0; 2], layer);
    }

    /// `draw_layer` into a pass whose target has `format` (the renderer's own, or one from
    /// `add_format`) and whose top-left pixel sits at `origin` in window device pixels: zero for
    /// the frame target, `rune::render::EffectSite::origin` inside an isolated layer. Effects are
    /// shaded in window coordinates; the viewport is shifted so they land in that target, so they
    /// take the layer's opacity, blur and clip when it composites. Resets the viewport after.
    pub fn draw_layer_in(&self, pass: &mut rune_gpu::RenderPass<'_>, format: rune_gpu::TextureFormat, origin: [f32; 2], layer: usize) {
        if self.viewport[0] == 0 || self.viewport[1] == 0 || !origin[0].is_finite() || !origin[1].is_finite() {
            return;
        }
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
    pub fn draw_all(&self, pass: &mut rune_gpu::RenderPass<'_>, layers: &[FxLayer], place: Option<Place>) {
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
    pub fn set_layer_backdrop(&mut self, device: &rune_gpu::Device, backdrop: &rune_gpu::TextureView, layer: usize) {
        let Some(Some(p)) = self.prepared.get(layer).copied() else { return };
        if !p.needs_backdrop { return; }
        let src = self.binds.key(p.bind).0[1].clone();
        let blurred = if p.blur_px > 0.0 {
            self.blur.as_ref().map_or(&self.dummy, |b| &b.result)
        } else {
            &self.dummy
        };
        let enc = 2 | usize::from(p.backdrop_srgb);
        let bind = fx1(&mut self.binds, device, &self.bgl1, &self.sampler, (&self.uniforms, self.u_stride), [backdrop, &src, blurred], enc);
        self.prepared[layer].as_mut().unwrap().bind = bind;
    }

    /// Fill mips 1.. of a mask pyramid from its level 0 (render the mask into `pyramid.level(0)` first).
    pub fn build_mips(&self, device: &rune_gpu::Device, encoder: &mut rune_gpu::CommandEncoder, pyramid: &MaskPyramid) {
        let binds = pyramid.binds.get_or_init(|| {
            (1..pyramid.mips)
                .map(|lvl| {
                    device.create_bind_group(&rune_gpu::BindGroupDescriptor {
                        label: Some("fx mip"),
                        layout: &self.mip_bgl,
                        entries: &[
                            rune_gpu::BindGroupEntry {
                                binding: 0,
                                resource: rune_gpu::BindingResource::TextureView(&pyramid.levels[(lvl - 1) as usize]),
                            },
                            rune_gpu::BindGroupEntry { binding: 1, resource: rune_gpu::BindingResource::Sampler(&self.sampler) },
                        ],
                    })
                })
                .collect()
        });
        let [mip] = self.mip.get();
        for (lvl, bg) in (1..pyramid.mips).zip(binds) {
            let mut pass = encoder.begin_render_pass(&rune_gpu::RenderPassDescriptor {
                label: Some("fx mip"),
                color_attachments: &[Some(rune_gpu::RenderPassColorAttachment {
                    view: &pyramid.levels[lvl as usize],
                    depth_slice: None,
                    resolve_target: None,
                    ops: rune_gpu::Operations { load: rune_gpu::LoadOp::Clear(rune_gpu::Color::TRANSPARENT), store: rune_gpu::StoreOp::Store },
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
    pub texture: rune_gpu::Texture,
    /// All mips: bind this as the layer source.
    pub view: rune_gpu::TextureView,
    /// One view per mip level (level 0 is the render target for the mask itself).
    pub levels: Vec<rune_gpu::TextureView>,
    pub mips: u32,
    pub size: [u32; 2],
    binds: std::sync::OnceLock<Vec<rune_gpu::BindGroup>>,
}

impl MaskPyramid {
    pub const FORMAT: rune_gpu::TextureFormat = rune_gpu::TextureFormat::Rgba16Float;

    pub fn new(device: &rune_gpu::Device, width: u32, height: u32) -> MaskPyramid {
        let width = width.max(1);
        let height = height.max(1);
        let mips = (32 - width.max(height).leading_zeros()).clamp(1, 7);
        let texture = device.create_texture(&rune_gpu::TextureDescriptor {
            label: Some("fx mask pyramid"),
            size: rune_gpu::Extent3d { width, height, depth_or_array_layers: 1 },
            mip_level_count: mips,
            sample_count: 1,
            dimension: rune_gpu::TextureDimension::D2,
            format: Self::FORMAT,
            usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT | rune_gpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        let view = texture.create_view(&Default::default());
        let levels = (0..mips)
            .map(|m| {
                texture.create_view(&rune_gpu::TextureViewDescriptor {
                    base_mip_level: m,
                    mip_level_count: Some(1),
                    ..Default::default()
                })
            })
            .collect();
        MaskPyramid { texture, view, levels, mips, size: [width, height], binds: std::sync::OnceLock::new() }
    }
}
