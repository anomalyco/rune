//! rune-light: real-time lighting for Rune UIs.
//!
//! Every Rune element is an analytic rounded rect, so a frame is an exact 2D distance field for free. rune-light
//! extrudes the elements marked as occluders into short slabs standing on the UI plane and lights them:
//!
//! 1. **Surface buffer** (full res, instanced quads): topmost primitive's own SDF, outward gradient, top z, id.
//! 2. **Field** (half res, compute): exact union SDF of occluders + the nearest slab's z range, and a GI distance.
//! 3. **Soft shadows** (half res, compute): per light, sphere tracing the field from each receiver toward a
//!    spherical source with Quílez/Aaltonen's penumbra estimate; contact-hardening comes out of the geometry.
//!    Optional "air" trace at the light's height for god rays.
//! 4. **GI** (optional, quarter res): 2D radiance cascades; emitters light their neighbours, cards bounce.
//! 5. **Composite** (full res): UI colour as albedo, bevel normals from the SDF, GGX highlights, rim hairlines,
//!    contact AO, text with a contrast floor, and [`OutputResolve`] (default: opaque, SDR-referred soft shoulder even
//!    on float targets, plus sRGB + dither on non-sRGB normalized targets).
//!
//! Zero lights and no emitters: [`LightRenderer::render`] records nothing and returns `false`; draw the UI as usual.

// Deny `unsafe_code` at the crate root; every other module retains `#![forbid(unsafe_code)]`.
// The sole `#[allow(unsafe_code)]` in this crate is the field-sum-verified `Pod`/`Zeroable`
// implementation on public GPU ABI structs (`Prim`, `Light`, `Glass`, `GlassLight`) in `pod.rs`.
#![deny(unsafe_code)]

#[cfg(all(test, not(target_arch = "wasm32")))]
mod abi_tests;
pub mod cpu;
pub mod glass;
mod gpu;
mod metal;
#[cfg(test)]
mod metal_tests;
mod pod;
mod poly;
mod prim;
mod render;
mod resolve;
#[cfg(test)]
mod resolve_tests;
mod dxbc;
#[cfg(test)]
mod dxbc_tests;
#[cfg(test)]
mod size_tests;
mod spv;
#[cfg(test)]
mod spv_tests;
mod targets;
mod timing;
mod wgsl;

pub use glass::Glass;
pub use glass::GlassCapacityError;
pub use glass::GlassLight;
pub use glass::GlassRenderer;
pub use glass::GlassSettings;
pub use poly::MAX_POLYGON_EDGES;
pub use poly::PolygonBuffer;
pub use prim::Light;
pub use prim::Prim;
pub use resolve::OutputAlpha;
pub use resolve::OutputResolve;
pub use resolve::ResolveMode;
use gpu::{BindCache, bgl, bind, compute, gi_module, layout, module, texture, tv};
use targets::Targets;

use std::sync::atomic::{AtomicBool, Ordering};

pub const MAX_LIGHTS: usize = 8;
pub const FLAG_OCCLUDER: u32 = 1;
pub const FLAG_EMISSIVE: u32 = 2;
pub const FLAG_RAISED: u32 = 4;
/// Seen only by the GI tracer's distance field: marks where [`Scene::emission`] may glow. Never a surface.
pub const FLAG_GI_HINT: u32 = 8;
/// Its own pixels skip lighting and show the designed colour; it still casts, occludes and glows into the GI.
pub const FLAG_UNLIT: u32 = 16;
/// Shape is a closed polygon or multi-contour even-odd path stored in a [`PolygonBuffer`].
pub const FLAG_POLYGON: u32 = 32;
/// Shape is an exact circular annulus (ring) built with [`Prim::ring`].
pub const FLAG_RING: u32 = 64;

#[derive(Clone, Copy, Debug)]
pub struct TextPolicy {
    /// Text never gets darker than this share of its design colour.
    pub floor: f32,
    /// Nor brighter than this.
    pub ceiling: f32,
    /// 0 = text ignores lighting, 1 = text takes the surface's light (clamped).
    pub lit: f32,
    /// Share of the surface highlight that shows over glyphs.
    pub specular: f32,
}

impl Default for TextPolicy {
    fn default() -> Self {
        TextPolicy { floor: 0.82, ceiling: 1.25, lit: 1.0, specular: 0.15 }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Gi {
    /// Fluence → irradiance on surfaces.
    pub strength: f32,
    /// Fluence added as glow in the air (visible on dark backgrounds).
    pub air: f32,
    /// Share of the direct light a card re-emits (one bounce).
    pub bounce: f32,
    /// Absorption per gi texel inside cards (how far light bleeds into them).
    pub absorption: f32,
    /// Gain on [`Scene::emission`] (linear radiance per gi texel).
    pub emission: f32,
}

impl Default for Gi {
    fn default() -> Self {
        Gi { strength: 1.0, air: 0.12, bounce: 0.25, absorption: 0.35, emission: 1.0 }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Settings {
    /// Linear ambient irradiance; the UI looks exactly as designed at 1.0.
    pub ambient: [f32; 3],
    pub exposure: f32,
    pub text: TextPolicy,
    pub gi: Option<Gi>,
    pub background_gloss: f32,
    pub background_roughness: f32,
    /// Contact darkening on the floor around raised cards.
    pub contact_ao: f32,
    /// Hairline rim catch on occluder edges facing a light.
    pub rim: f32,
    /// God-ray strength over occluders relative to the gaps.
    pub shafts_over: f32,
    /// Added to the UI colour as albedo for direct light and GI only (linear). Dark UI colours are nearly black as
    /// materials; this lets light pools and shadows read on them while ambient keeps the designed look.
    pub albedo_floor: f32,
    /// Seed for the dither pattern; output is a pure function of inputs, time and seed.
    pub seed: f32,
    pub time: f32,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            ambient: [0.55, 0.55, 0.58],
            exposure: 1.0,
            text: TextPolicy::default(),
            gi: None,
            background_gloss: 0.4,
            background_roughness: 0.55,
            contact_ao: 0.35,
            rim: 0.6,
            shafts_over: 0.35,
            albedo_floor: 0.025,
            seed: 0.0,
            time: 0.0,
        }
    }
}

/// What to light this frame.
pub struct Scene<'a> {
    pub prims: &'a [Prim],
    pub lights: &'a [Light],
    pub settings: Settings,
    /// Extra linear emission at output resolution (effect layers such as electric arcs) that enters the GI as
    /// glowing medium. Mark where it can be with [`Prim::gi_hint`] rects.
    pub emission: Option<&'a rune_gpu::TextureView>,
}

/// GPU time per pass in milliseconds (needs `Features::TIMESTAMP_QUERY`).
#[derive(Clone, Copy, Debug, Default)]
pub struct Timings {
    pub field: f64,
    pub shadows: f64,
    pub gi: f64,
    /// GI breakdown: media from the primitives, each cascade (index = level), fluence.
    pub gi_scene: f64,
    pub cascades: [f64; CASCADES as usize],
    pub fluence: f64,
    /// Surface buffer + composite render passes (frame total minus the compute passes).
    pub raster: f64,
    /// First pass start to last pass end.
    pub total: f64,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct FrameU {
    sf: [f32; 4],
    gs: [f32; 4],
    ambient: [f32; 4],
    counts: [u32; 4],
    misc: [f32; 4],
    text: [f32; 4],
    gi: [f32; 4],
    bg: [f32; 4],
    ext: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Cascade {
    n: u32,
    count: u32,
    merge: u32,
    pad1: u32,
}

const _: () = {
    assert!(std::mem::size_of::<FrameU>() == 144);
    assert!(std::mem::offset_of!(FrameU, sf) == 0);
    assert!(std::mem::offset_of!(FrameU, gs) == 16);
    assert!(std::mem::offset_of!(FrameU, ambient) == 32);
    assert!(std::mem::offset_of!(FrameU, counts) == 48);
    assert!(std::mem::offset_of!(FrameU, misc) == 64);
    assert!(std::mem::offset_of!(FrameU, text) == 80);
    assert!(std::mem::offset_of!(FrameU, gi) == 96);
    assert!(std::mem::offset_of!(FrameU, bg) == 112);
    assert!(std::mem::offset_of!(FrameU, ext) == 128);
    assert!(std::mem::size_of::<Cascade>() == 16);
    assert!(std::mem::offset_of!(Cascade, n) == 0);
    assert!(std::mem::offset_of!(Cascade, count) == 4);
    assert!(std::mem::offset_of!(Cascade, merge) == 8);
    assert!(std::mem::offset_of!(Cascade, pad1) == 12);
};

impl FrameU {
    #[inline]
    const fn to_words(&self) -> [u32; 36] {
        [
            self.sf[0].to_bits(), self.sf[1].to_bits(), self.sf[2].to_bits(), self.sf[3].to_bits(),
            self.gs[0].to_bits(), self.gs[1].to_bits(), self.gs[2].to_bits(), self.gs[3].to_bits(),
            self.ambient[0].to_bits(), self.ambient[1].to_bits(), self.ambient[2].to_bits(), self.ambient[3].to_bits(),
            self.counts[0], self.counts[1], self.counts[2], self.counts[3],
            self.misc[0].to_bits(), self.misc[1].to_bits(), self.misc[2].to_bits(), self.misc[3].to_bits(),
            self.text[0].to_bits(), self.text[1].to_bits(), self.text[2].to_bits(), self.text[3].to_bits(),
            self.gi[0].to_bits(), self.gi[1].to_bits(), self.gi[2].to_bits(), self.gi[3].to_bits(),
            self.bg[0].to_bits(), self.bg[1].to_bits(), self.bg[2].to_bits(), self.bg[3].to_bits(),
            self.ext[0].to_bits(), self.ext[1].to_bits(), self.ext[2].to_bits(), self.ext[3].to_bits(),
        ]
    }
}

impl Cascade {
    #[inline]
    const fn to_words(&self) -> [u32; 4] {
        [self.n, self.count, self.merge, self.pad1]
    }
}

pub const CASCADES: u32 = 5;
const UNIFORM_SLOTS: u64 = 1 + 2 * CASCADES as u64;
const QUERIES: u32 = 12 + 2 * CASCADES;
const GI_SCALE: f32 = 0.125;
pub(crate) const INITIAL_PRIMS: usize = 256;
pub(crate) const PRIM_MIN_BYTES: u64 = (INITIAL_PRIMS * std::mem::size_of::<Prim>()) as u64;
pub(crate) const INITIAL_POLY_EDGES: usize = 256;
pub(crate) const POLY_MIN_BYTES: u64 = (INITIAL_POLY_EDGES * std::mem::size_of::<[f32; 4]>()) as u64;

#[inline]
pub(crate) fn uniform_binding(buffer: &rune_gpu::Buffer, offset: u64, size: u64) -> rune_gpu::BindingResource<'_> {
    rune_gpu::BindingResource::Buffer(rune_gpu::BufferBinding { buffer, offset, size: rune_gpu::BufferSize::new(size) })
}

#[inline]
pub(crate) fn frame_binding(uniforms: &rune_gpu::Buffer) -> rune_gpu::BindingResource<'_> {
    uniform_binding(uniforms, 0, std::mem::size_of::<FrameU>() as u64)
}

#[inline]
pub(crate) const fn cascade_slot_offset(u_stride: u64, n: usize, merge: bool) -> u64 {
    let base = if merge { 1 } else { 1 + CASCADES as u64 };
    (base + n as u64) * u_stride
}

pub struct LightRenderer {
    pub width: u32,
    pub height: u32,
    field_size: (u32, u32),
    gi_size: (u32, u32),
    uniforms: rune_gpu::Buffer,
    u_stride: u64,
    prims: rune_staging::GrowBuffer,
    /// Allocated lazily on the first frame with polygon edges; while `None`, `lights` serves as the
    /// unused read-only storage stand-in so rect-only renderers allocate no extra GPU buffer.
    poly_edges: Option<rune_staging::GrowBuffer>,
    lights: rune_gpu::Buffer,
    sampler: rune_gpu::Sampler,
    gbuf_pipe: rune_gpu::RenderPipeline,
    gbuf_bgl: rune_gpu::BindGroupLayout,
    gbuf_bg: rune_gpu::BindGroup,
    field_pipe: rune_gpu::ComputePipeline,
    field_bgl: rune_gpu::BindGroupLayout,
    shadow_pipe: rune_gpu::ComputePipeline,
    gi_bg0: rune_gpu::BindGroup,
    scene_pipe: rune_gpu::ComputePipeline,
    scene_bgl: rune_gpu::BindGroupLayout,
    cascade_pipe: rune_gpu::ComputePipeline,
    cascade_bgl: rune_gpu::BindGroupLayout,
    fluence_pipe: rune_gpu::ComputePipeline,
    fluence_bgl: rune_gpu::BindGroupLayout,
    comp_pipe: rune_gpu::RenderPipeline,
    noop_pipe: rune_gpu::ComputePipeline,
    comp_bgl: rune_gpu::BindGroupLayout,
    black: rune_gpu::TextureView,
    /// One black view per cascade, for `inspect` before GI runs.
    blacks: Vec<rune_gpu::TextureView>,
    t: Targets,
    /// Keyed on the prim buffer, the polygon edge buffer, and the extra emission.
    scene_bg: BindCache<(rune_gpu::Buffer, rune_gpu::Buffer, Option<rune_gpu::TextureView>)>,
    /// Keyed on the prim buffer, base, text and fluence.
    comp_bg: BindCache<(rune_gpu::Buffer, [rune_gpu::TextureView; 3])>,
    /// Made on the first timed frame.
    query: Option<(rune_gpu::QuerySet, rune_gpu::Buffer, rune_gpu::Buffer)>,
    /// The device has `Features::TIMESTAMP_QUERY`.
    timestamps: bool,
    /// Record pass times: set by [`LightRenderer::set_timing`] or the first [`LightRenderer::read_timings`].
    timing: AtomicBool,
    /// Whether the last recorded frame wrote timestamps.
    timed: bool,
    /// Whether the last timed frame ran GI; without it the GI queries aren't written.
    timed_gi: bool,
    /// Compute passes the last `render` recorded.
    compute_passes: u32,
    period: f32,
    staging: rune_staging::Staging,
    /// Target format the composite writes. Float formats (`Rgba16Float`, `Rgba32Float`) skip manual sRGB encode and
    /// dither to store linear light; other non-sRGB formats receive manual sRGB encode + dither. Dynamic-range
    /// tone mapping and alpha default to [`OutputResolve::SDR_OPAQUE`] (opaque `alpha = 1.0`, `0.8 -> 1.0` soft
    /// shoulder) even on float targets; configure with [`LightRenderer::set_output_resolve`].
    pub output_format: rune_gpu::TextureFormat,
    output_resolve: OutputResolve,
    /// Also trace every cascade's own interval without the merge, for inspection ([`LightRenderer::inspect`]).
    pub inspect: bool,
}

/// The GI pass's intermediate buffers, for inspection and visualisation. All are `Rgba16Float`.
pub struct Inspect<'a> {
    /// Half resolution: x occluder distance, y/z nearest occluder's z range, w distance to anything the GI sees.
    pub field: &'a rune_gpu::TextureView,
    /// gi resolution: rgb σ·L of emitters, a σ.
    pub emission: &'a rune_gpu::TextureView,
    /// gi resolution: rgb coverage × bounce radiance, a card coverage.
    pub occluders: &'a rune_gpu::TextureView,
    /// Per level, merged with every level above: probe (px, py) direction d at texel (px·b + d mod b, py·b + d / b),
    /// b = 2^(n+1); rgb radiance, a transmittance.
    pub merged: &'a [rune_gpu::TextureView],
    /// Per level, its own interval only (valid when `inspect` was on for the frame).
    pub own: &'a [rune_gpu::TextureView],
    /// gi resolution fluence (cascade 0's directions averaged).
    pub fluence: &'a rune_gpu::TextureView,
    /// Probe grid of cascade 0 in gi texels.
    pub gi_size: (u32, u32),
    /// Output px per gi texel.
    pub texel: f32,
    pub field_size: (u32, u32),
}

/// Clamp output dimensions to at least `1×1` and derive half-res `field_size` and 16-aligned `gi_size`.
fn renderer_sizes(width: u32, height: u32) -> ((u32, u32), (u32, u32), (u32, u32)) {
    let width = width.max(1);
    let height = height.max(1);
    let field_size = (width.div_ceil(2), height.div_ceil(2));
    let gi_size = (width.div_ceil(8).div_ceil(16) * 16, height.div_ceil(8).div_ceil(16) * 16);
    ((width, height), field_size, gi_size)
}

impl LightRenderer {
    /// `width`×`height` device px output in `output_format` (zero dimensions are clamped to `1`). Pass times are
    /// recorded only once timing is on ([`LightRenderer::set_timing`]) and the device has `Features::TIMESTAMP_QUERY`.
    pub fn new(device: &rune_gpu::Device, queue: &rune_gpu::Queue, width: u32, height: u32, output_format: rune_gpu::TextureFormat) -> LightRenderer {
        crate::metal::register_builtin_library();
        crate::dxbc::register_builtin_library();
        crate::spv::register_builtin_library();
        use rune_gpu::ShaderStages as S;
        let c = S::COMPUTE;
        let f = S::FRAGMENT;
        let vf = S::VERTEX_FRAGMENT;
        let u_stride = u64::from(device.limits().min_uniform_buffer_offset_alignment.max(256)).next_power_of_two();
        let uniforms = device.create_buffer(&rune_gpu::BufferDescriptor {
            label: Some("light uniforms"),
            size: UNIFORM_SLOTS * u_stride,
            usage: rune_gpu::BufferUsages::UNIFORM | rune_gpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let prims = rune_staging::GrowBuffer::new(
            device,
            "light prims",
            rune_gpu::BufferUsages::STORAGE | rune_gpu::BufferUsages::COPY_DST,
            std::mem::size_of::<Prim>(),
            INITIAL_PRIMS,
            0,
        );
        let lights = device.create_buffer(&rune_gpu::BufferDescriptor {
            label: Some("lights"),
            size: (MAX_LIGHTS * std::mem::size_of::<Light>()) as u64,
            usage: rune_gpu::BufferUsages::STORAGE | rune_gpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let stride = u_stride as usize;
        let cascade_size = std::mem::size_of::<Cascade>();
        let mut cascades = vec![0u8; 2 * CASCADES as usize * stride];
        for n in 0..CASCADES as usize {
            for merge in [true, false] {
                let off = (cascade_slot_offset(u_stride, n, merge) - u_stride) as usize;
                let cascade = Cascade { n: n as u32, count: CASCADES, merge: u32::from(merge), pad1: 0 };
                cascades[off..off + cascade_size].copy_from_slice(bytemuck::bytes_of(&cascade.to_words()));
            }
        }
        queue.write_buffer(&uniforms, u_stride, &cascades);
        let sampler = device.create_sampler(&rune_gpu::SamplerDescriptor {
            label: Some("light linear"),
            mag_filter: rune_gpu::FilterMode::Linear,
            min_filter: rune_gpu::FilterMode::Linear,
            ..Default::default()
        });

        let gbuf_bgl = layout(device, "gbuf", &[bgl::uniform(0, vf), bgl::storage(1, vf), bgl::storage(2, f)]);
        let gm = module(device, "light gbuffer", wgsl::GBUFFER);
        let gpl = device.create_pipeline_layout(&rune_gpu::PipelineLayoutDescriptor { label: None, bind_group_layouts: &[Some(&gbuf_bgl)], immediate_size: 0 });
        let gbuf_pipe = device.create_render_pipeline(&rune_gpu::RenderPipelineDescriptor {
            label: Some("light gbuffer"),
            layout: Some(&gpl),
            vertex: rune_gpu::VertexState { module: &gm, entry_point: Some("vs"), compilation_options: Default::default(), buffers: &[] },
            primitive: rune_gpu::PrimitiveState { topology: rune_gpu::PrimitiveTopology::TriangleStrip, ..Default::default() },
            depth_stencil: None,
            multisample: Default::default(),
            fragment: Some(rune_gpu::FragmentState {
                module: &gm,
                entry_point: Some("fs"),
                compilation_options: Default::default(),
                targets: &[
                    Some(rune_gpu::ColorTargetState { format: rune_gpu::TextureFormat::Rgba16Float, blend: None, write_mask: rune_gpu::ColorWrites::ALL }),
                    Some(rune_gpu::ColorTargetState { format: rune_gpu::TextureFormat::R32Uint, blend: None, write_mask: rune_gpu::ColorWrites::ALL }),
                ],
            }),
            multiview_mask: None,
            cache: None,
        });

        let field_bgl = layout(
            device,
            "field",
            &[bgl::uniform(0, c), bgl::storage(1, c), bgl::store(2, rune_gpu::TextureViewDimension::D2), bgl::storage(3, c)],
        );
        let fm = module(device, "light field", wgsl::FIELD);
        let field_pipe = compute(device, "light field", &fm, "main", &[&field_bgl]);

        let shadow_bgl = layout(
            device,
            "shadow",
            &[
                bgl::uniform(0, c),
                bgl::storage(1, c),
                bgl::f2(2, c),
                bgl::sampler(3, c),
                bgl::f2(4, c),
                bgl::store(5, rune_gpu::TextureViewDimension::D2Array),
                bgl::store(6, rune_gpu::TextureViewDimension::D2Array),
            ],
        );
        let sm = module(device, "light shadow", wgsl::SHADOW);
        let shadow_pipe = compute(device, "light shadow", &sm, "main", &[&shadow_bgl]);

        let gi_bgl0 = layout(device, "gi0", &[bgl::uniform(0, c)]);
        let scene_bgl = layout(
            device,
            "gi scene",
            &[
                bgl::storage(0, c),
                bgl::storage(1, c),
                bgl::f2a(2, c),
                bgl::f2(3, c),
                bgl::sampler(4, c),
                bgl::store(5, rune_gpu::TextureViewDimension::D2),
                bgl::store(6, rune_gpu::TextureViewDimension::D2),
                bgl::storage(7, c),
            ],
        );
        let scene_pipe = compute(device, "gi scene", &gi_module(device, "gi scene", "scene"), "scene", &[&gi_bgl0, &scene_bgl]);
        let cascade_bgl = layout(
            device,
            "gi cascade",
            &[
                bgl::uniform(0, c),
                bgl::f2(1, c),
                bgl::f2(2, c),
                bgl::f2(3, c),
                bgl::sampler(4, c),
                bgl::f2(5, c),
                bgl::store(6, rune_gpu::TextureViewDimension::D2),
                bgl::f2(7, c),
            ],
        );
        let cascade_pipe =
            compute(device, "gi cascade", &gi_module(device, "gi cascade", "cascades"), "cascade", &[&gi_bgl0, &cascade_bgl]);
        let fluence_bgl = layout(device, "gi fluence", &[bgl::f2(0, c), bgl::store(1, rune_gpu::TextureViewDimension::D2)]);
        let fluence_pipe =
            compute(device, "gi fluence", &gi_module(device, "gi fluence", "fluence"), "fluence", &[&gi_bgl0, &fluence_bgl]);

        let comp_bgl = layout(
            device,
            "composite",
            &[
                bgl::uniform(0, f),
                bgl::storage(1, f),
                bgl::storage(2, f),
                bgl::f2(3, f),
                bgl::f2(4, f),
                bgl::f2(5, f),
                bgl::u2(6, f),
                bgl::f2a(7, f),
                bgl::f2a(8, f),
                bgl::f2(9, f),
                bgl::f2(10, f),
                bgl::sampler(11, f),
            ],
        );
        let cm = module(device, "light composite", wgsl::COMPOSITE);
        let cpl = device.create_pipeline_layout(&rune_gpu::PipelineLayoutDescriptor { label: None, bind_group_layouts: &[Some(&comp_bgl)], immediate_size: 0 });
        let comp_pipe = device.create_render_pipeline(&rune_gpu::RenderPipelineDescriptor {
            label: Some("light composite"),
            layout: Some(&cpl),
            vertex: rune_gpu::VertexState { module: &cm, entry_point: Some("vs"), compilation_options: Default::default(), buffers: &[] },
            primitive: rune_gpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: Default::default(),
            fragment: Some(rune_gpu::FragmentState {
                module: &cm,
                entry_point: Some("fs"),
                compilation_options: Default::default(),
                targets: &[Some(rune_gpu::ColorTargetState { format: output_format, blend: None, write_mask: rune_gpu::ColorWrites::ALL })],
            }),
            multiview_mask: None,
            cache: None,
        });

        let noop_pipe = compute(device, "light ts marker", &module(device, "noop", gpu::NOOP), "noop", &[]);
        let gbuf_bg = bind(device, &gbuf_bgl, [frame_binding(&uniforms), prims.as_entire_binding(), lights.as_entire_binding()]);
        let gi_bg0 = bind(device, &gi_bgl0, [frame_binding(&uniforms)]);
        let black = texture(device, "light black", 1, 1, 1, rune_gpu::TextureFormat::Rgba16Float, rune_gpu::TextureUsages::TEXTURE_BINDING | rune_gpu::TextureUsages::COPY_DST);
        queue.write_texture(
            rune_gpu::TexelCopyTextureInfo { texture: &black, mip_level: 0, origin: rune_gpu::Origin3d::ZERO, aspect: rune_gpu::TextureAspect::All },
            &[0u8; 8],
            rune_gpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(8), rows_per_image: Some(1) },
            rune_gpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
        );
        let black = black.create_view(&Default::default());

        let ((width, height), field_size, gi_size) = renderer_sizes(width, height);
        let t = Self::targets(device, width, height, field_size, &uniforms, prims.buffer(), &lights, &sampler, [&field_bgl, &shadow_bgl]);
        LightRenderer {
            width,
            height,
            field_size,
            gi_size,
            uniforms,
            u_stride,
            prims,
            poly_edges: None,
            lights,
            sampler,
            gbuf_pipe,
            gbuf_bgl,
            gbuf_bg,
            field_pipe,
            field_bgl,
            shadow_pipe,
            gi_bg0,
            scene_pipe,
            scene_bgl,
            cascade_pipe,
            cascade_bgl,
            fluence_pipe,
            fluence_bgl,
            comp_pipe,
            noop_pipe,
            comp_bgl,
            blacks: vec![black.clone(); CASCADES as usize],
            black,
            t,
            scene_bg: BindCache::new(),
            comp_bg: BindCache::new(),
            query: None,
            timestamps: device.features().contains(rune_gpu::Features::TIMESTAMP_QUERY),
            timing: AtomicBool::new(false),
            timed: false,
            timed_gi: false,
            compute_passes: 0,
            period: queue.get_timestamp_period(),
            staging: rune_staging::Staging::new(device, queue),
            output_format,
            output_resolve: OutputResolve::SDR_OPAQUE,
            inspect: false,
        }
    }

    /// The half-resolution visibility texture (2 layers × 4 lights), for debugging and the CPU reference check.
    pub fn visibility_texture(&self) -> &rune_gpu::Texture {
        &self.t.vis_tex
    }

    pub fn field_size(&self) -> (u32, u32) {
        self.field_size
    }

    /// The GI pass's intermediate buffers from the last recorded frame.
    /// Before GI first runs, its buffers are black.
    pub fn inspect(&self) -> Inspect<'_> {
        let g = self.t.gi.as_ref();
        Inspect {
            field: &self.t.field,
            emission: g.map_or(&self.black, |g| &g.scene_emit),
            occluders: g.map_or(&self.black, |g| &g.scene_occ),
            merged: g.map_or(&self.blacks, |g| &g.levels),
            own: g.map_or(&self.blacks, |g| &g.own),
            fluence: g.map_or(&self.black, |g| &g.fluence),
            gi_size: self.gi_size,
            texel: 1.0 / GI_SCALE,
            field_size: self.field_size,
        }
    }
}
