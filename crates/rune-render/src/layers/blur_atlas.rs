//! Batched per-frame Gaussian blur atlas for all eligible blurred layers (including `N = 1`,
//! explicit `El::blur`, `Transition::blur`, and nested blurred layers).
//!
//! Three blur tiers share one atlas texture per nesting depth:
//! - **Small σ (`<= 1.33 px`):** 0 blur passes — captured crisp and blurred inline via the exact
//!   2D tensor product of paired linear taps (3×3 or 5×5) during compositing.
//! - **Direct (`1.33 < σ <= 3.0 px`):** 2 instanced passes (H into `ScratchPool::primary`, V back
//!   into the atlas with `LoadOp::Load`) using precomputed paired taps (at most 6 taps).
//! - **Reduced (`σ > 3.0 px`):** 4 instanced passes (area box prefilter -> reduced H -> reduced V
//!   -> bilinear reconstruct back into the atlas with `LoadOp::Load`) through `ScratchPool`.
//!
//! Pass 0 capture shifts tile instances into atlas pixel space via `Instance::translate` and binds
//! ONE page-level `projection = [0, 0, page_w, page_h]` per atlas page, keeping capture pipeline
//! and bind-group switches O(pages) instead of O(N).

mod capture;
pub mod encode;
pub mod gpu;
pub mod pack;
pub mod plan;
pub mod wgsl;

use std::mem::{offset_of, size_of};
use std::sync::Arc;
#[cfg(any(test, feature = "test-hooks"))]
use std::sync::atomic::{AtomicU64, Ordering};

use bytemuck::{Pod, Zeroable};

use super::*;
pub use pack::{BlurAtlasPlan, PackInput, PackedPage, PackedTile, atlas_page_size, pack_depth_pages, pack_reduced_layout};

/// Maximum sigma in device pixels that composites inline via 2D tap product with 0 blur passes.
pub const SMALL_SIGMA_MAX: f32 = 1.33;

/// Maximum sigma in device pixels that runs 2-pass Direct separable Gaussian; wider sigmas run
/// 4-pass Reduced Gaussian matching `layer_blur::Mode::Reduced`.
pub const DIRECT_SIGMA_MAX: f32 = 3.0;

/// Maximum atlas page side in device pixels; entries exceeding the atlas side fall back to their
/// own `Disposition::Render` target and still blur.
pub const MAX_ATLAS_DIM: u32 = 8192;

/// Sentinel parent identity distinguishing nested `BlurAtlas`-in-`BlurAtlas` composite bind groups
/// from `Target::identity` (which starts at 1).
pub const ATLAS_PARENT_ID: u64 = u64::MAX;

/// Which blur execution tier a tile's sigma selects.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BlurTier {
    Small,
    Direct,
    Reduced,
}

#[inline]
pub fn blur_tier(sigma: f32, size: [u32; 2]) -> BlurTier {
    let s = sigma.clamp(0.001, layer_blur::MAX_SIGMA);
    if s <= SMALL_SIGMA_MAX {
        BlurTier::Small
    } else if s <= DIRECT_SIGMA_MAX {
        BlurTier::Direct
    } else {
        let fsize = [size[0] as f32, size[1] as f32];
        let red = layer_blur::reduced_extent(fsize, s);
        if red != fsize { BlurTier::Reduced } else { BlurTier::Direct }
    }
}

/// Per-tile instanced vertex record for blur-atlas H/V, prefilter, and reconstruct passes (80 B).
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub struct BlurAtlasQuad {
    pub dst_rect: [f32; 4],
    pub src_rect: [f32; 4],
    pub taps0: [f32; 4],
    pub taps1: [f32; 4],
    pub taps2: [f32; 4],
}

/// Uniform buffer for one blur-atlas pass (16 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub struct BlurPassUniform {
    /// `[target_w, target_h, mode (0=H, 1=V, 2=Prefilter, 3=Reconstruct), 0.0]`.
    pub config: [f32; 4],
}

const _: () = {
    assert!(size_of::<BlurAtlasQuad>() == 80);
    assert!(offset_of!(BlurAtlasQuad, dst_rect) == 0);
    assert!(offset_of!(BlurAtlasQuad, src_rect) == 16);
    assert!(offset_of!(BlurAtlasQuad, taps0) == 32);
    assert!(offset_of!(BlurAtlasQuad, taps1) == 48);
    assert!(offset_of!(BlurAtlasQuad, taps2) == 64);
    assert!(size_of::<BlurPassUniform>() == 16);
};

const BLUR_QUAD_ATTRS: [wgpu::VertexAttribute; 5] = [
    wgpu::VertexAttribute { format: wgpu::VertexFormat::Float32x4, offset: 0, shader_location: 0 },
    wgpu::VertexAttribute { format: wgpu::VertexFormat::Float32x4, offset: 16, shader_location: 1 },
    wgpu::VertexAttribute { format: wgpu::VertexFormat::Float32x4, offset: 32, shader_location: 2 },
    wgpu::VertexAttribute { format: wgpu::VertexFormat::Float32x4, offset: 48, shader_location: 3 },
    wgpu::VertexAttribute { format: wgpu::VertexFormat::Float32x4, offset: 64, shader_location: 4 },
];

/// Deterministic ABI hash of `blur_atlas.wgsl`'s bind-group layout and `BlurAtlasQuad` vertex layout
/// for DX12 precompiled bytecode freshness checks.
pub const fn blur_atlas_abi_hash() -> u64 {
    const fn mix(acc: u64, v: u64) -> u64 {
        (acc ^ v).wrapping_mul(0x0000_0100_0000_01b3)
    }
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    h = mix(h, 0x424c_5552_4154_4c53);
    h = mix(h, size_of::<BlurAtlasQuad>() as u64);
    h = mix(h, size_of::<BlurPassUniform>() as u64);
    h = mix(h, BLUR_QUAD_ATTRS.len() as u64);
    let mut i = 0;
    while i < BLUR_QUAD_ATTRS.len() {
        h = mix(h, BLUR_QUAD_ATTRS[i].offset);
        h = mix(h, BLUR_QUAD_ATTRS[i].shader_location as u64);
        i += 1;
    }
    h
}

/// Computes exact paired linear taps `(w0, [o1, w1, o2, w2])` for Small-σ (`<= 1.33 px`)
/// 2D-product compositing, matching `layer_blur::kernel`.
#[inline]
pub fn make_small_taps(sigma: f32) -> (f32, [f32; 4]) {
    let s = sigma.clamp(0.001, SMALL_SIGMA_MAX);
    let radius = ((3.0 * s).ceil() as usize).min(4);
    let weight = |x: usize| {
        let d = x as f32 / s;
        (-0.5 * d * d).exp()
    };
    let sum = 1.0 + 2.0 * (1..=radius).map(weight).sum::<f32>();
    let w0 = 1.0 / sum;
    let mut out = [0.0f32; 4];
    let mut pair = 0usize;
    for x in (1..=radius).step_by(2) {
        let a = weight(x);
        let b = if x < radius { weight(x + 1) } else { 0.0 };
        let w = a + b;
        if w > 0.0 && pair < 2 {
            out[pair * 2] = x as f32 + b / w;
            out[pair * 2 + 1] = w / sum;
            pair += 1;
        }
    }
    (w0, out)
}

/// Computes one [`BlurAtlasQuad`] for a 1D separable Gaussian pass with `sigma`.
#[inline]
pub fn make_blur_quad(dst_rect: [f32; 4], src_rect: [f32; 4], sigma: f32) -> BlurAtlasQuad {
    let s = sigma.clamp(0.001, layer_blur::MAX_SIGMA);
    let radius = ((3.0 * s).ceil() as usize).min(48);
    let inv_2sigma2 = -0.5 / (s * s);
    let weight = |x: usize| {
        let xf = x as f32;
        (xf * xf * inv_2sigma2).exp()
    };
    let sum = 1.0 + 2.0 * (1..=radius).map(weight).sum::<f32>();
    if radius > 10 {
        return BlurAtlasQuad {
            dst_rect,
            src_rect,
            taps0: [inv_2sigma2, 1.0 / sum, radius as f32, 0.0],
            taps1: [0.0; 4],
            taps2: [0.0, 0.0, 0.0, -1.0],
        };
    }
    let mut pairs = [[0.0f32; 2]; 5];
    let mut count = 0usize;
    for x in (1..=radius).step_by(2) {
        let a = weight(x);
        let b = if x < radius { weight(x + 1) } else { 0.0 };
        let w = a + b;
        if w > 0.0 && count < 5 {
            pairs[count] = [x as f32 + b / w, w / sum];
            count += 1;
        }
    }
    BlurAtlasQuad {
        dst_rect,
        src_rect,
        taps0: [1.0 / sum, pairs[0][0], pairs[0][1], pairs[1][0]],
        taps1: [pairs[1][1], pairs[2][0], pairs[2][1], pairs[3][0]],
        taps2: [pairs[3][1], pairs[4][0], pairs[4][1], count as f32],
    }
}

/// Computes the 4 quads `[prefilter, reduced_h, reduced_v, reconstruct]` for one Reduced tile,
/// matching `layer_blur::Scratch::prepare_uniforms_cold` variance subtraction exactly.
#[inline]
pub fn make_reduced_quads(
    full_rect: [f32; 4],
    red_rect: [f32; 4],
    sigma: f32,
) -> [BlurAtlasQuad; 4] {
    let s = sigma.clamp(0.001, layer_blur::MAX_SIGMA);
    let sx = full_rect[2] / red_rect[2].max(1.0);
    let sy = full_rect[3] / red_rect[3].max(1.0);
    let vx = (sx * sx - 1.0) * 0.25;
    let vy = (sy * sy - 1.0) * 0.25;
    let sig_x = (s * s - vx).max(1e-6).sqrt() / sx;
    let sig_y = (s * s - vy).max(1e-6).sqrt() / sy;
    let pre = BlurAtlasQuad { dst_rect: red_rect, src_rect: full_rect, ..BlurAtlasQuad::zeroed() };
    let h = make_blur_quad(red_rect, red_rect, sig_x);
    let v = make_blur_quad(red_rect, red_rect, sig_y);
    let rec = BlurAtlasQuad { dst_rect: full_rect, src_rect: red_rect, ..BlurAtlasQuad::zeroed() };
    [pre, h, v, rec]
}

/// Lazily compiled pipelines for batched blur passes and atlas compositing.
pub struct BlurAtlasPipelines {
    blur_bind_layout: wgpu::BindGroupLayout,
    blur_pipeline_layout: wgpu::PipelineLayout,
    blur_sampler: wgpu::Sampler,
    blur_shader: Option<crate::dxbc::Shaders>,
    blur_entries: Vec<(wgpu::TextureFormat, wgpu::RenderPipeline)>,
    composite_layout: wgpu::PipelineLayout,
    composite_shader: Option<crate::dxbc::Shaders>,
    composite_entries: Vec<(wgpu::TextureFormat, wgpu::RenderPipeline)>,
}

impl BlurAtlasPipelines {
    pub fn new(device: &wgpu::Device, bind_layout: &wgpu::BindGroupLayout) -> Self {
        let blur_bind_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("blur atlas inputs"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: std::num::NonZeroU64::new(size_of::<BlurPassUniform>() as u64),
                    },
                    count: None,
                },
            ],
        });
        let blur_pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("blur atlas"),
            bind_group_layouts: &[Some(&blur_bind_layout)],
            immediate_size: 0,
        });
        let blur_sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("blur atlas linear"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let composite_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("blur atlas composite"),
            bind_group_layouts: &[Some(bind_layout)],
            immediate_size: 0,
        });
        Self {
            blur_bind_layout,
            blur_pipeline_layout,
            blur_sampler,
            blur_shader: None,
            blur_entries: Vec::new(),
            composite_layout,
            composite_shader: None,
            composite_entries: Vec::new(),
        }
    }

    pub fn drop_shader_modules(&mut self) {
        self.blur_shader = None;
        self.composite_shader = None;
    }

    pub fn bind_blur_input(
        &self,
        device: &wgpu::Device,
        label: &'static str,
        view: &wgpu::TextureView,
        uniform: &wgpu::Buffer,
    ) -> wgpu::BindGroup {
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some(label),
            layout: &self.blur_bind_layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(view) },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(&self.blur_sampler) },
                wgpu::BindGroupEntry { binding: 2, resource: uniform.as_entire_binding() },
            ],
        })
    }

    pub fn ensure_blur(&mut self, device: &wgpu::Device, format: wgpu::TextureFormat) {
        if self.blur_entries.iter().any(|(f, _)| *f == format) {
            return;
        }
        let pipeline_cache = super::super::pipelines::cache::borrow_pipeline_cache(device);
        let make = |shaders: &crate::dxbc::Shaders| {
            let vbuf = wgpu::VertexBufferLayout {
                array_stride: size_of::<BlurAtlasQuad>() as u64,
                step_mode: wgpu::VertexStepMode::Instance,
                attributes: &BLUR_QUAD_ATTRS,
            };
            shaders.create_render_pipeline(
                device,
                &crate::dxbc::RenderPipelineSpec {
                    label: Some("blur atlas pass"),
                    layout: Some(&self.blur_pipeline_layout),
                    vertex_entry: Some("vs_blur_atlas"),
                    vertex_buffers: &[Some(vbuf)],
                    primitive: super::super::metallib::uber_primitive(),
                    fragment_entry: Some("fs_blur_atlas"),
                    fragment_constants: &[],
                    targets: &[Some(wgpu::ColorTargetState {
                        format,
                        blend: None,
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                    cache: pipeline_cache.as_deref(),
                },
            )
        };
        let pipeline = if let Some(s) = self.blur_shader.as_ref() {
            make(s)
        } else {
            #[cfg(target_os = "windows")]
            let precompiled = super::super::dxbc::blur_atlas(device, wgsl::BLUR_WGSL, &make);
            #[cfg(not(target_os = "windows"))]
            let precompiled: Option<(crate::dxbc::Shaders, wgpu::RenderPipeline)> = None;
            if let Some((s, p)) = precompiled {
                self.blur_shader = Some(s);
                p
            } else {
                let s = crate::dxbc::Shaders::from_wgsl(device, Some("blur atlas pass"), wgsl::BLUR_WGSL);
                let p = make(&s);
                self.blur_shader = Some(s);
                p
            }
        };
        super::super::pipelines::cache::note_pipeline_compiled(device);
        self.blur_entries.push((format, pipeline));
    }

    pub fn ensure_for_format(&mut self, device: &wgpu::Device, format: wgpu::TextureFormat) {
        if self.composite_entries.iter().any(|(f, _)| *f == format) {
            return;
        }
        let pipeline_cache = super::super::pipelines::cache::borrow_pipeline_cache(device);
        let make = |shaders: &crate::dxbc::Shaders| {
            shaders.create_render_pipeline(
                device,
                &crate::dxbc::RenderPipelineSpec {
                    label: Some("blur atlas composite"),
                    layout: Some(&self.composite_layout),
                    vertex_entry: Some("vs_blur_atlas_composite"),
                    vertex_buffers: &[Some(super::super::metallib::uber_vertex_layout())],
                    primitive: super::super::metallib::uber_primitive(),
                    fragment_entry: Some("fs_blur_atlas_composite"),
                    fragment_constants: &[],
                    targets: &[Some(wgpu::ColorTargetState {
                        format,
                        blend: Some(super::super::blend_mode_state(BlendMode::Normal)),
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                    cache: pipeline_cache.as_deref(),
                },
            )
        };
        let pipeline = if let Some(s) = self.composite_shader.as_ref() {
            make(s)
        } else {
            let src = wgsl::composite_source();
            #[cfg(target_os = "windows")]
            let precompiled = super::super::dxbc::blur_atlas_composite(device, src, &make);
            #[cfg(not(target_os = "windows"))]
            let precompiled: Option<(crate::dxbc::Shaders, wgpu::RenderPipeline)> = None;
            if let Some((s, p)) = precompiled {
                self.composite_shader = Some(s);
                p
            } else {
                let s = crate::dxbc::Shaders::from_wgsl(device, Some("blur atlas composite"), src);
                let p = make(&s);
                self.composite_shader = Some(s);
                p
            }
        };
        super::super::pipelines::cache::note_pipeline_compiled(device);
        self.composite_entries.push((format, pipeline));
    }

    #[inline]
    pub fn get_blur(&self, format: wgpu::TextureFormat) -> Option<&wgpu::RenderPipeline> {
        self.blur_entries.iter().find(|(f, _)| *f == format).map(|(_, p)| p)
    }

    #[inline]
    pub fn get_composite(&self, format: wgpu::TextureFormat) -> Option<&wgpu::RenderPipeline> {
        self.composite_entries.iter().find(|(f, _)| *f == format).map(|(_, p)| p)
    }
}

/// Shared per-page projection slab lease (`[0, 0, page_w, page_h]`) and image/glyph page bind
/// groups for Pass 0 capture (O(pages) bind groups, never O(N)).
pub struct AtlasCaptureSlot {
    pub slab_slot: slab::SlabSlot,
    pub slab_gen: u64,
    pub binding: u64,
    pub base: wgpu::BindGroup,
    pub images: Vec<Option<wgpu::BindGroup>>,
    pub glyphs: Vec<Option<wgpu::BindGroup>>,
    pub bound_images: Vec<(usize, u64)>,
    pub bound_glyphs: Vec<(usize, u64)>,
    pub needed_images: Vec<usize>,
    pub needed_glyphs: Vec<usize>,
}

impl AtlasCaptureSlot {
    #[inline]
    pub fn clear_bound_images(&mut self) {
        self.images.clear();
        self.bound_images.clear();
    }

    #[inline]
    pub fn clear_bound_pages(&mut self) {
        self.images.clear();
        self.glyphs.clear();
        self.bound_images.clear();
        self.bound_glyphs.clear();
    }
}

/// One ordered draw command inside an atlas page's Pass 0 capture.
#[derive(Clone, Copy, Debug)]
pub enum CaptureCmd {
    /// Draws translated plain instances `range.0..range.1` from `page.capture_instances`.
    Plain {
        bind: BatchBind,
        scissor: [u32; 4],
        range: (u32, u32),
    },
    /// Composites an already-blurred inner-depth `BlurAtlas` child tile into this outer page.
    NestedChild {
        child_page: u16,
        nested_quad_idx: u32,
        scissor: [u32; 4],
    },
}

/// One active tile inside an [`AtlasPage`].
#[derive(Clone, Copy, Debug)]
pub struct ActiveAtlasTile {
    pub layer_index: usize,
    pub rect: [f32; 4],
    pub atlas_pos: [u32; 2],
    pub size: [u32; 2],
    pub tier: BlurTier,
    /// Pre-built composite quad (also read when compositing this tile into an outer blur atlas).
    pub composite_quad: Instance,
}

/// One physical blur-atlas page texture plus its shared capture slot, Direct/Reduced blur passes,
/// and composite buffers.
pub struct AtlasPage {
    pub depth: u16,
    pub format: wgpu::TextureFormat,
    pub texture: rune_staging::OwnedTexture,
    pub view: wgpu::TextureView,
    pub active_size: [u32; 2],
    /// Single page-level capture projection (`[0, 0, active_size[0], active_size[1]]`) + page binds.
    pub capture: AtlasCaptureSlot,
    pub capture_instances: rune_staging::OwnedBuffer,
    pub capture_instances_cap: usize,
    pub nested_quads: rune_staging::OwnedBuffer,
    pub nested_quads_cap: usize,
    pub capture_cmds: Vec<CaptureCmd>,
    pub direct_extent: [u32; 2],
    pub direct_count: u32,
    pub reduced_extent: [u32; 2],
    pub reduced_count: u32,
    /// [0] Direct H, [1] Direct V, [2] Reduced Pre, [3] Reduced H, [4] Reduced V, [5] Reduced Rec.
    pub pass_uniforms: [rune_staging::OwnedBuffer; 6],
    /// [0] Direct H, [1] Reduced Pre (both reading `self.view`).
    pub atlas_binds: [wgpu::BindGroup; 2],
    /// [0] Direct V, [1] Reduced H, [2] Reduced Rec (all reading `ScratchPool::primary`).
    pub primary_binds: Option<[wgpu::BindGroup; 3]>,
    pub primary_gen: u64,
    /// Reduced V reading `ScratchPool::work`.
    pub work_bind: Option<wgpu::BindGroup>,
    pub work_gen: u64,
    pub direct_quads: rune_staging::OwnedBuffer,
    pub direct_quads_cap: usize,
    pub reduced_quads: rune_staging::OwnedBuffer,
    pub reduced_quads_cap: usize,
    pub composite_quads: rune_staging::OwnedBuffer,
    pub composite_quads_cap: usize,
    pub main_composite: wgpu::BindGroup,
    pub parent_composites: Vec<((u64, u32), wgpu::BindGroup)>,
    pub composite_binding: u64,
    pub composite_slab_gen: u64,
    pub tiles: Vec<ActiveAtlasTile>,
    pub rendered_sig: Option<(u64, u64)>,
    pub rendered_fade_stops: [u32; 2],
    pub rendered_image_mask: u64,
    pub encoded_lost_gen: u64,
    pub encoded_error_gen: u64,
    pub encode_sync: Arc<super::encode::TargetEncodeSync>,
    pub skip_render: bool,
}

impl AtlasPage {
    #[inline]
    pub fn texture_bytes(&self) -> u64 {
        super::super::residency::texture_logical_bytes(&self.texture)
    }

    #[inline]
    pub fn blur_passes(&self) -> usize {
        if self.skip_render || self.tiles.is_empty() {
            return 0;
        }
        (if self.direct_count > 0 { 2 } else { 0 })
            + (if self.reduced_count > 0 { 4 } else { 0 })
    }

    #[inline]
    pub fn invalidate_render_reuse(&mut self) {
        self.rendered_sig = None;
        self.rendered_fade_stops = [0; 2];
        self.rendered_image_mask = 0;
        self.skip_render = false;
        self.encode_sync.invalidate();
    }

    #[inline]
    pub fn clear_pool_bindings(&mut self) {
        self.primary_binds = None;
        self.primary_gen = 0;
        self.work_bind = None;
        self.work_gen = 0;
    }

    #[inline]
    pub fn clear_stale_pool_bindings(&mut self, pool: &layer_blur::ScratchPool) {
        if pool.primary_view().is_none() || self.primary_gen != pool.primary_gen() {
            self.primary_binds = None;
            self.primary_gen = 0;
        }
        if pool.work_view().is_none() || self.work_gen != pool.work_gen() {
            self.work_bind = None;
            self.work_gen = 0;
        }
    }

    #[inline]
    pub fn composite_bind_for(&self, parent_key: Option<(u64, u32)>) -> Option<&wgpu::BindGroup> {
        match parent_key {
            None => Some(&self.main_composite),
            Some(key) => self
                .parent_composites
                .iter()
                .find(|(k, _)| *k == key)
                .map(|(_, bg)| bg),
        }
    }
}

/// Per-renderer batched blur-atlas state owned by `Layers`.
#[derive(Default)]
pub struct BlurAtlasState {
    pub pipelines: Option<BlurAtlasPipelines>,
    pub pages: Vec<AtlasPage>,
    pub active_pages: usize,
    pub layer_map: Vec<Option<(u16, u32)>>,
    #[cfg(any(test, feature = "test-hooks"))]
    pub max_atlas_dim_override: Option<u32>,
    #[cfg(any(test, feature = "test-hooks"))]
    pub encoded_bind_switches: AtomicU64,
    #[cfg(any(test, feature = "test-hooks"))]
    pub encoded_pipeline_switches: AtomicU64,
}

impl BlurAtlasState {
    #[inline]
    pub fn has_targets(&self) -> bool {
        !self.pages.is_empty()
    }

    #[inline]
    pub fn has_active(&self) -> bool {
        self.active_pages > 0
    }

    #[inline]
    pub fn has_active_scratch_blur(&self) -> bool {
        self.pages[..self.active_pages]
            .iter()
            .any(|p| !p.skip_render && (p.direct_count > 0 || p.reduced_count > 0))
    }

    #[inline]
    pub fn active_pages(&self) -> &[AtlasPage] {
        &self.pages[..self.active_pages]
    }

    #[inline]
    pub fn active_pages_mut(&mut self) -> &mut [AtlasPage] {
        &mut self.pages[..self.active_pages]
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[inline]
    pub fn reset_encode_counters(&self) {
        self.encoded_bind_switches.store(0, Ordering::Relaxed);
        self.encoded_pipeline_switches.store(0, Ordering::Relaxed);
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[inline]
    pub fn encode_switch_counts(&self) -> (u64, u64) {
        (
            self.encoded_pipeline_switches.load(Ordering::Relaxed),
            self.encoded_bind_switches.load(Ordering::Relaxed),
        )
    }

    #[inline]
    pub fn blur_passes(&self) -> usize {
        self.pages[..self.active_pages]
            .iter()
            .map(AtlasPage::blur_passes)
            .sum()
    }

    #[inline]
    pub fn lookup(&self, layer_index: usize) -> Option<(usize, usize)> {
        self.layer_map
            .get(layer_index)
            .copied()
            .flatten()
            .map(|(p, s)| (usize::from(p), s as usize))
    }

    pub fn bytes(&self) -> u64 {
        self.pages
            .iter()
            .fold(0u64, |acc, p| acc.saturating_add(p.texture_bytes()))
    }

    pub fn invalidate_render_reuse(&mut self) {
        for p in &mut self.pages {
            p.invalidate_render_reuse();
        }
    }

    pub fn invalidate_image_page(&mut self, page: usize) {
        let bit = 1u64 << page.min(63);
        for p in &mut self.pages {
            if (p.rendered_image_mask & bit) != 0 {
                p.invalidate_render_reuse();
            }
        }
    }

    pub fn clear_pool_bindings(&mut self) {
        for p in &mut self.pages {
            p.clear_pool_bindings();
        }
    }

    pub fn clear_stale_pool_bindings(&mut self, pool: &layer_blur::ScratchPool) {
        for p in &mut self.pages {
            p.clear_stale_pool_bindings(pool);
        }
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub fn has_pool_bindings(&self) -> bool {
        self.pages
            .iter()
            .any(|p| p.primary_binds.is_some() || p.work_bind.is_some())
    }

    pub fn release_targets(&mut self) {
        self.pages.clear();
        self.active_pages = 0;
        self.layer_map.clear();
    }

    pub fn clear_all(&mut self) {
        self.release_targets();
        self.pipelines = None;
    }

    pub fn add_layer_stats(&self, stats: &mut LayerStats) {
        for p in &self.pages[..self.active_pages] {
            stats.targets += 1;
            stats.bytes += p.texture_bytes();
            if !p.skip_render && !p.tiles.is_empty() {
                stats.extra_passes += 1 + p.blur_passes();
            }
        }
    }

    pub fn collect_residency(&self, tally: &mut crate::residency::LayerTally<'_>) -> u64 {
        use crate::residency::LayerSurfaceClass as C;
        let mut active = 0u64;
        for (i, p) in self.pages.iter().enumerate() {
            let b = p.texture_bytes();
            if i < self.active_pages {
                tally.add_pinned(C::ActiveMonolithic, b, b, 1);
                active += 1;
            } else {
                tally.add_evictable(C::Spare, b, 0, 1);
            }
        }
        active
    }

    pub fn collect_gpu_resources(&self, out: &mut crate::residency::GpuResourceUsage) {
        use crate::residency::GpuResourceKind as K;
        for (i, p) in self.pages.iter().enumerate() {
            let kind = if i < self.active_pages {
                K::LayerTargetsLive
            } else {
                K::LayerTargetsSpare
            };
            out.kind_mut(kind).add(p.texture_bytes(), 1);
            let u_bytes: u64 = p.pass_uniforms.iter().map(|b| b.size()).sum();
            out.kind_mut(K::UniformBuffers)
                .add(u_bytes, p.pass_uniforms.len() as u32);
            let v_bytes = p
                .capture_instances
                .size()
                .saturating_add(p.nested_quads.size())
                .saturating_add(p.direct_quads.size())
                .saturating_add(p.reduced_quads.size())
                .saturating_add(p.composite_quads.size());
            out.kind_mut(K::InstanceBuffers).add(v_bytes, 5);
        }
    }
}
