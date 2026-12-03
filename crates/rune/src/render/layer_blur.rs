//! Separable premultiplied Gaussian. Wider kernels use continuously scaled intermediate
//! resolution; the final reconstruction returns to the layer so composite bindings stay stable.
use bytemuck::{Pod, Zeroable};

use super::instance::shader_consts;

pub(crate) const MAX_SIGMA: f32 = 64.0;
// Not `clamp`: that passes a NaN through, and a NaN blur radius must blur nothing.
#[allow(clippy::manual_clamp)]
pub(crate) fn sigma(value: f32) -> f32 { value.max(0.0).min(MAX_SIGMA) }
const TAPS: usize = shader_consts::LAYER_BLUR_TAPS; // centre + ceil(3 * MAX_SIGMA / 2) pairs; padded for Pod arrays

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub(super) struct Uniforms {
    pub(super) meta: [f32; 4], // used width, height, axis (0 horizontal), tap count
    pub(super) mapping: [f32; 4], // output->input scale xy
    pub(super) taps: [[f32; 4]; TAPS], // offset, weight; vec4 stride matches WGSL uniform arrays
}

const _: () = {
    assert!(std::mem::size_of::<Uniforms>() == 2080);
    assert!(std::mem::offset_of!(Uniforms, meta) == 0);
    assert!(std::mem::offset_of!(Uniforms, mapping) == 16);
    assert!(std::mem::offset_of!(Uniforms, taps) == 32);
};

#[derive(Clone)]
pub(super) struct Pipeline {
    pipelines: [wgpu::RenderPipeline; 5],
    layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
}

pub(super) struct Scratch {
    texture: wgpu::Texture,
    view: wgpu::TextureView,
    /// The reduced work target, allocated the first time a blur needs one and kept after.
    work: Option<(wgpu::Texture, wgpu::TextureView, wgpu::BindGroup)>,
    uniforms: [wgpu::Buffer; 4],
    bindings: [wgpu::BindGroup; 4],
    additive: bool,
    mode: Mode,
    /// Set by `forget_uniforms`: the next `prepare` writes even when nothing changed.
    stale: bool,
    #[cfg(test)]
    pub uniform_writes: usize,
}

/// How a blur runs, and the inputs its uniforms were written for.
#[derive(Clone, Copy)]
enum Mode {
    /// Nothing prepared yet: the next `prepare` writes whatever it is given.
    Unprepared,
    /// Two passes: horizontal into `view`, vertical into the destination, at `size`.
    Direct { size: [f32; 2], sigma: f32 },
    /// Four passes through `reduced`: downsample, blur, blur back up, then reconstruct at `size`.
    Reduced { size: [f32; 2], reduced: [f32; 2], sigma: f32 },
}

impl Mode {
    /// Whether `prepare` can leave the uniforms this mode wrote alone.
    fn matches(&self, size: [f32; 2], sigma: f32) -> bool {
        match self {
            Mode::Unprepared => false,
            Mode::Direct { size: s, sigma: g } | Mode::Reduced { size: s, sigma: g, .. } => *s == size && *g == sigma,
        }
    }

    fn passes(&self) -> usize { if matches!(self, Mode::Reduced { .. }) { 4 } else { 2 } }
}

/// The pass's shader (`layer_blur.wgsl`).
pub(crate) const WGSL: &str = super::uber_wgsl::LAYER_BLUR;

/// Each pipeline's `MODE` and `ADDITIVE` overrides, in `Pipeline::pipelines`' order.
pub(crate) const MODES: [(f64, f64); 5] = [
    (shader_consts::LAYER_BLUR_MODE_BLUR as f64, 0.0),
    (shader_consts::LAYER_BLUR_MODE_BLUR as f64, 1.0),
    (shader_consts::LAYER_BLUR_MODE_PREFILTER as f64, 0.0),
    (shader_consts::LAYER_BLUR_MODE_PREFILTER as f64, 1.0),
    (shader_consts::LAYER_BLUR_MODE_RECONSTRUCT as f64, 0.0),
];

impl Pipeline {
    /// The pipelines for layers of `format` (`layers::FORMAT`), reusing the per-device cache
    /// when available.
    pub fn new(device: &wgpu::Device, format: wgpu::TextureFormat) -> Self {
        let precompiled = super::pipelines::cache::pass_precompiled();
        let cache = (format != wgpu::TextureFormat::Rgba8Snorm)
            .then(|| super::pipelines::cache::for_device(device))
            .flatten();
        if let Some(cached) = cache.as_ref().and_then(|c| c.get_layer_blur(format, precompiled)) {
            return cached;
        }
        let built = Self::new_uncached(device, format);
        if let Some(c) = &cache {
            c.put_layer_blur(format, precompiled, built.clone());
        }
        built
    }

    /// Builds fresh layer-blur pipelines for `format` without consulting or updating the cache.
    pub(super) fn new_uncached(device: &wgpu::Device, format: wgpu::TextureFormat) -> Self {
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("gaussian inputs"), entries: &[
                wgpu::BindGroupLayoutEntry { binding: 0, visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture { sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2, multisampled: false }, count: None },
                wgpu::BindGroupLayoutEntry { binding: 1, visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering), count: None },
                wgpu::BindGroupLayoutEntry { binding: 2, visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None }, count: None },
            ],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("gaussian"), bind_group_layouts: &[Some(&layout)], immediate_size: 0,
        });
        // One pipeline per `MODES` entry: from WGSL, its `MODE` and `ADDITIVE` overrides set here; from
        // DX12 bytecode (`fragments[i]`), compiled in by regen_dxbc.
        let make = |vertex: &wgpu::ShaderModule, fragments: &[&wgpu::ShaderModule; 5], overrides: bool| std::array::from_fn(|i| {
            let (mode, additive) = MODES[i];
            let constants = [(shader_consts::LAYER_BLUR_OVERRIDE_MODE, mode), (shader_consts::LAYER_BLUR_OVERRIDE_ADDITIVE, additive)];
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("layer gaussian"), layout: Some(&pipeline_layout),
                vertex: wgpu::VertexState { module: vertex, entry_point: Some("vs"), compilation_options: Default::default(), buffers: &[] },
                primitive: Default::default(), depth_stencil: None, multisample: Default::default(),
                fragment: Some(wgpu::FragmentState { module: fragments[i], entry_point: Some("fs"),
                    compilation_options: wgpu::PipelineCompilationOptions { constants: if overrides { &constants } else { &[] }, ..Default::default() },
                    targets: &[Some(wgpu::ColorTargetState { format, blend: None, write_mask: wgpu::ColorWrites::ALL })] }),
                multiview_mask: None, cache: None,
            })
        });
        #[cfg(target_os = "windows")]
        let precompiled = super::dxbc::layer_blur(device, WGSL, |m| make(&m[0], &[&m[1], &m[2], &m[3], &m[4], &m[5]], false));
        #[cfg(not(target_os = "windows"))]
        let precompiled = None;
        #[allow(clippy::unnecessary_literal_unwrap, reason = "off Windows there is no precompiled bytecode, so the option is a literal None")]
        let pipelines = precompiled.unwrap_or_else(|| {
            let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("layer gaussian"), source: wgpu::ShaderSource::Wgsl(WGSL.into()) });
            make(&shader, &[&shader; 5], true)
        });
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("gaussian linear taps"), mag_filter: wgpu::FilterMode::Linear, min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        Self { pipelines, layout, sampler }
    }

    pub fn scratch(&self, device: &wgpu::Device, source: &wgpu::Texture) -> Scratch {
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("layer gaussian scratch"), size: source.size(), mip_level_count: 1, sample_count: 1,
            dimension: wgpu::TextureDimension::D2, format: super::layers::FORMAT,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING, view_formats: &[],
        });
        let view = texture.create_view(&Default::default());
        let input = source.create_view(&Default::default());
        let uniforms = std::array::from_fn(|_| device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("gaussian taps"), size: std::mem::size_of::<Uniforms>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false,
        }));
        let bindings = std::array::from_fn(|axis| device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("gaussian input"), layout: &self.layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(if axis == 0 { &input } else { &view }) },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(&self.sampler) },
                wgpu::BindGroupEntry { binding: 2, resource: uniforms[axis].as_entire_binding() },
            ],
        }));
        Scratch { texture, view, uniforms, bindings, work: None, additive: false, mode: Mode::Unprepared,
            stale: false, #[cfg(test)] uniform_writes: 0 }
    }

    pub fn encode(&self, encoder: &mut wgpu::CommandEncoder, scratch: &Scratch, destination: &wgpu::TextureView) {
        let (size, reduced) = match scratch.mode {
            Mode::Unprepared => return,
            Mode::Direct { size, .. } => (size, None),
            Mode::Reduced { size, reduced, .. } => (size, Some(reduced)),
        };
        let work = reduced.map(|_| scratch.work.as_ref().expect("a reduced blur allocates its work target"));
        for axis in 0..if reduced.is_some() { 4 } else { 2 } {
            let (view, bind, at) = match (reduced, work) {
                (Some(reduced), Some((_, work, bind))) => match axis {
                    0 => (&scratch.view, &scratch.bindings[0], reduced),
                    1 => (work, &scratch.bindings[1], reduced),
                    2 => (&scratch.view, bind, reduced),
                    _ => (destination, &scratch.bindings[3], size),
                },
                _ => (if axis == 0 { &scratch.view } else { destination }, &scratch.bindings[axis], size),
            };
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("layer gaussian axis"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment { view, depth_slice: None, resolve_target: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT), store: wgpu::StoreOp::Store } })],
                ..Default::default()
            });
            pass.set_viewport(0.0, 0.0, at[0], at[1], 0.0, 1.0);
            let pipeline = match (reduced.is_some(), axis) {
                (true, 3) => 4,
                (true, 0) => 2 + usize::from(scratch.additive),
                _ => usize::from(axis == 0 && scratch.additive),
            };
            pass.set_pipeline(&self.pipelines[pipeline]);
            pass.set_bind_group(0, bind, &[]);
            pass.draw(0..3, 0..1);
        }
    }
}

impl Scratch {
    pub fn bytes(&self) -> u64 {
        u64::from(self.texture.width()) * u64::from(self.texture.height()) * 8
            + self.work.as_ref().map_or(0, |(t, _, _)| u64::from(t.width()) * u64::from(t.height()) * 8)
    }
    pub fn passes(&self) -> usize { self.mode.passes() }

    /// Makes the next `prepare` write the uniforms again.
    pub fn forget_uniforms(&mut self) { self.stale = true; }

    pub fn prepare(&mut self, device: &wgpu::Device, pipeline: &Pipeline, staging: &rune_staging::Staging, size: [f32; 2], sigma: f32, additive: bool) -> bool {
        let sigma = sigma.clamp(0.001, MAX_SIGMA);
        if !self.stale && self.additive == additive && self.mode.matches(size, sigma) { return false; }
        let reduction = (sigma / 3.0).clamp(1.0, 8.0);
        let reduced = size.map(|v| (v / reduction).ceil());
        let next = if reduced != size {
            Mode::Reduced { size, reduced, sigma }
        } else {
            Mode::Direct { size, sigma }
        };
        let allocated = matches!(next, Mode::Reduced { .. }) && self.work.is_none();
        self.mode = next;
        self.additive = additive;
        self.stale = false;
        if allocated {
            // Allocate against the stable primary bucket, not each animated reduced size.
            let texture = device.create_texture(&wgpu::TextureDescriptor {
                label: Some("gaussian reduced work"), size: self.texture.size(), mip_level_count: 1, sample_count: 1,
                dimension: wgpu::TextureDimension::D2, format: super::layers::FORMAT,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING, view_formats: &[],
            });
            let view = texture.create_view(&Default::default());
            let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("gaussian reduced input"), layout: &pipeline.layout, entries: &[
                    wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&view) },
                    wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(&pipeline.sampler) },
                    wgpu::BindGroupEntry { binding: 2, resource: self.uniforms[2].as_entire_binding() },
                ],
            });
            self.work = Some((texture, view, bind));
        }
        let (passes, reduced) = match self.mode {
            Mode::Reduced { reduced, .. } => (4, reduced),
            _ => (2, size),
        };
        let scale = [size[0] / reduced[0], size[1] / reduced[1]];
        for pass in 0usize..passes {
            let axis = if passes == 4 { pass.saturating_sub(1).min(1) } else { pass };
            let input = if passes == 2 || pass == 0 { size } else { reduced };
            let mode = if passes == 2 {
                axis as u32
            } else {
                [shader_consts::LAYER_BLUR_MODE_PREFILTER, 0, 1, shader_consts::LAYER_BLUR_MODE_RECONSTRUCT][pass]
            };
            // Subtract the box prefilter + linear reconstruction variance from the Gaussian.
            let variance = (scale[axis] * scale[axis] - 1.0) * 0.25;
            let mut u = kernel((sigma * sigma - variance).sqrt() / scale[axis]);
            u.meta = [input[0], input[1], mode as f32, u.meta[3]];
            u.mapping = match mode {
                shader_consts::LAYER_BLUR_MODE_PREFILTER => [scale[0], scale[1], 0.0, 0.0],
                shader_consts::LAYER_BLUR_MODE_RECONSTRUCT => [1.0 / scale[0], 1.0 / scale[1], 0.0, 0.0],
                _ => [1.0, 1.0, 0.0, 0.0],
            };
            staging.write_buffer(&self.uniforms[pass], 0, bytemuck::bytes_of(&u));
            #[cfg(test)] { self.uniform_writes += 1; }
        }
        allocated
    }
}

fn kernel(sigma: f32) -> Uniforms {
    let radius = (3.0 * sigma).ceil() as usize;
    let weight = |x: usize| (-0.5 * (x as f32 / sigma).powi(2)).exp();
    let sum = 1.0 + 2.0 * (1..=radius).map(weight).sum::<f32>();
    let mut u = Uniforms::zeroed();
    u.taps[0][1] = 1.0 / sum;
    let mut count = 1;
    for x in (1..=radius).step_by(2) {
        let a = weight(x);
        let b = if x < radius { weight(x + 1) } else { 0.0 };
        let w = a + b;
        if w > 0.0 {
            u.taps[count] = [x as f32 + b / w, w / sum, 0.0, 0.0];
            count += 1;
        }
    }
    u.meta[3] = count as f32;
    u
}
