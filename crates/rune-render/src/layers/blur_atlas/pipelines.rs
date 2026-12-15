//! Lazily compiled GPU pipelines for batched blur-atlas passes and atlas compositing.

use std::mem::size_of;

use super::super::*;
use bytemuck::Zeroable;
use super::{
    BlurAtlasQuad, BlurPassUniform, COMPOSITE_MODE_DIRECT_V, COMPOSITE_MODE_DIRECT_V_LOOP,
    SMALL_SIGMA_MAX, wgsl,
};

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
        rune_gpu::register_effects_metallib();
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
        let pipeline_cache = super::super::super::pipelines::cache::borrow_pipeline_cache(device);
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
                    primitive: super::super::super::metallib::uber_primitive(),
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
            let precompiled = if format != wgpu::TextureFormat::Rgba8Snorm {
                super::super::super::dxbc::blur_atlas(device, wgsl::BLUR_WGSL, &make)
            } else {
                None
            };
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
        super::super::super::pipelines::cache::note_pipeline_compiled(device);
        self.blur_entries.push((format, pipeline));
    }

    pub fn ensure_for_format(&mut self, device: &wgpu::Device, format: wgpu::TextureFormat) {
        if self.composite_entries.iter().any(|(f, _)| *f == format) {
            return;
        }
        let pipeline_cache = super::super::super::pipelines::cache::borrow_pipeline_cache(device);
        let make = |shaders: &crate::dxbc::Shaders| {
            shaders.create_render_pipeline(
                device,
                &crate::dxbc::RenderPipelineSpec {
                    label: Some("blur atlas composite"),
                    layout: Some(&self.composite_layout),
                    vertex_entry: Some("vs_blur_atlas_composite"),
                    vertex_buffers: &[Some(super::super::super::metallib::uber_vertex_layout())],
                    primitive: super::super::super::metallib::uber_primitive(),
                    fragment_entry: Some("fs_blur_atlas_composite"),
                    fragment_constants: &[],
                    targets: &[Some(wgpu::ColorTargetState {
                        format,
                        blend: Some(super::super::super::blend_mode_state(BlendMode::Normal)),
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
            let precompiled = if format != wgpu::TextureFormat::Rgba8Snorm {
                super::super::super::dxbc::blur_atlas_composite(device, src, &make)
            } else {
                None
            };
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
        super::super::super::pipelines::cache::note_pipeline_compiled(device);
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
pub(super) const BLUR_QUAD_ATTRS: [wgpu::VertexAttribute; 5] = [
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

/// Encodes 1D vertical Gaussian tap parameters directly into a composite `Instance` for inline
/// Direct-V compositing from `ScratchPool::primary`.
#[inline]
pub fn write_direct_v_taps(quad: &mut Instance, sigma: f32) {
    let s = sigma.clamp(0.001, layer_blur::MAX_SIGMA);
    let radius = ((3.0 * s).ceil() as usize).min(48);
    let inv_2sigma2 = -0.5 / (s * s);
    let weight = |x: usize| {
        let xf = x as f32;
        (xf * xf * inv_2sigma2).exp()
    };
    let sum = 1.0 + 2.0 * (1..=radius).map(weight).sum::<f32>();
    if radius > 9 {
        quad.border = [inv_2sigma2, 1.0 / sum, radius as f32, 0.0];
        quad.fill[0] = 0.0;
        quad.fill[1] = 0.0;
        quad.fill[2] = 0.0;
        quad.params[1] = 0.0;
        quad.params[2] = 0.0;
        quad.params[3] = COMPOSITE_MODE_DIRECT_V_LOOP;
        return;
    }
    let mut pairs = [[0.0f32; 2]; 4];
    let mut count = 0usize;
    for x in (1..=radius).step_by(2) {
        if count >= 4 {
            break;
        }
        let a = weight(x);
        let b = if x < radius { weight(x + 1) } else { 0.0 };
        let w = a + b;
        if w > 0.0 {
            pairs[count] = [x as f32 + b / w, w / sum];
            count += 1;
        }
    }
    quad.border = [pairs[0][0], pairs[0][1], pairs[1][0], pairs[1][1]];
    quad.fill[0] = pairs[2][0];
    quad.fill[1] = pairs[2][1];
    quad.fill[2] = pairs[3][0];
    quad.params[1] = pairs[3][1];
    quad.params[2] = 1.0 / sum;
    quad.params[3] = COMPOSITE_MODE_DIRECT_V;
}

/// Computes one [`BlurAtlasQuad`] for a 1D separable Gaussian pass with `sigma` and optional
/// `Blend::PlusLighter` pre-blur clamping.
#[inline]
pub fn make_blur_quad_ex(
    dst_rect: [f32; 4],
    src_rect: [f32; 4],
    sigma: f32,
    additive: bool,
) -> BlurAtlasQuad {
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
            taps2: [0.0, 0.0, 0.0, if additive { -101.0 } else { -1.0 }],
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
    let meta = count as f32 + if additive { 100.0 } else { 0.0 };
    BlurAtlasQuad {
        dst_rect,
        src_rect,
        taps0: [1.0 / sum, pairs[0][0], pairs[0][1], pairs[1][0]],
        taps1: [pairs[1][1], pairs[2][0], pairs[2][1], pairs[3][0]],
        taps2: [pairs[3][1], pairs[4][0], pairs[4][1], meta],
    }
}

/// Computes one [`BlurAtlasQuad`] for a non-additive 1D separable Gaussian pass with `sigma`.
#[inline]
pub fn make_blur_quad(dst_rect: [f32; 4], src_rect: [f32; 4], sigma: f32) -> BlurAtlasQuad {
    make_blur_quad_ex(dst_rect, src_rect, sigma, false)
}

/// Computes the 4 quads `[prefilter, reduced_h, reduced_v, reconstruct]` for one Reduced tile,
/// matching `layer_blur::Scratch::prepare_uniforms_cold` variance subtraction exactly.
#[inline]
pub fn make_reduced_quads_ex(
    full_rect: [f32; 4],
    red_rect: [f32; 4],
    sigma: f32,
    additive: bool,
) -> [BlurAtlasQuad; 4] {
    let s = sigma.clamp(0.001, layer_blur::MAX_SIGMA);
    let sx = full_rect[2] / red_rect[2].max(1.0);
    let sy = full_rect[3] / red_rect[3].max(1.0);
    let vx = (sx * sx - 1.0) * 0.25;
    let vy = (sy * sy - 1.0) * 0.25;
    let sig_x = (s * s - vx).max(1e-6).sqrt() / sx;
    let sig_y = (s * s - vy).max(1e-6).sqrt() / sy;
    let pre = BlurAtlasQuad {
        dst_rect: red_rect,
        src_rect: full_rect,
        taps2: [0.0, 0.0, 0.0, if additive { 1.0 } else { 0.0 }],
        ..BlurAtlasQuad::zeroed()
    };
    let h = make_blur_quad(red_rect, red_rect, sig_x);
    let v = make_blur_quad(red_rect, red_rect, sig_y);
    let rec = BlurAtlasQuad { dst_rect: full_rect, src_rect: red_rect, ..BlurAtlasQuad::zeroed() };
    [pre, h, v, rec]
}

#[inline]
pub fn make_reduced_quads(
    full_rect: [f32; 4],
    red_rect: [f32; 4],
    sigma: f32,
) -> [BlurAtlasQuad; 4] {
    make_reduced_quads_ex(full_rect, red_rect, sigma, false)
}
