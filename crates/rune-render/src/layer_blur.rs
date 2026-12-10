//! Separable premultiplied Gaussian. Wider kernels use continuously scaled intermediate
//! resolution; the final reconstruction returns to the layer so composite bindings stay stable.
use bytemuck::{Pod, Zeroable};

use super::instance::shader_consts;

pub const MAX_SIGMA: f32 = rune_paint::MAX_LAYER_BLUR_SIGMA;
#[inline]
pub fn sigma(value: f32) -> f32 { rune_paint::layer_blur_sigma(value) }
const TAPS: usize = shader_consts::LAYER_BLUR_TAPS; // centre + ceil(3 * MAX_SIGMA / 2) pairs; padded for Pod arrays

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub struct Uniforms {
    pub meta: [f32; 4], // used width, height, axis (0 horizontal), tap count
    pub mapping: [f32; 4], // output->input scale xy
    pub taps: [[f32; 4]; TAPS], // offset, weight; vec4 stride matches WGSL uniform arrays
}

const _: () = {
    assert!(std::mem::size_of::<Uniforms>() == 2080);
    assert!(std::mem::offset_of!(Uniforms, meta) == 0);
    assert!(std::mem::offset_of!(Uniforms, mapping) == 16);
    assert!(std::mem::offset_of!(Uniforms, taps) == 32);
};

#[derive(Clone)]
pub struct Pipeline {
    pub format: wgpu::TextureFormat,
    pub pipelines: [wgpu::RenderPipeline; 5],
    pub layout: wgpu::BindGroupLayout,
    pub sampler: wgpu::Sampler,
}

/// Bucket granularity for layer-blur intermediate textures (matches `layers::plan::BUCKET`).
const WORK_BUCKET: u32 = 64;

/// Computes bucketed dimensions (in `WORK_BUCKET` steps, clamped to `cap`) for a layer-blur
/// intermediate texture covering `target`. On initial allocation or when `have` exceeds four times
/// `need`'s area, chooses the tight bucket so static wide blurs use minimal VRAM. When an existing
/// texture must grow (for example while `sigma` animates down toward 3 px), doubles the
/// overflowing axis so reallocations stay logarithmic across the sweep.
pub fn work_target_size(have: Option<[u32; 2]>, target: [f32; 2], cap: [u32; 2]) -> [u32; 2] {
    let cap = [cap[0].max(1), cap[1].max(1)];
    let need = [0, 1].map(|k| {
        let px = (target[k].ceil().max(1.0) as u32).min(cap[k]);
        px.checked_next_multiple_of(WORK_BUCKET).unwrap_or(cap[k]).min(cap[k])
    });
    let area = |s: [u32; 2]| u64::from(s[0]) * u64::from(s[1]);
    let limit = area(need).saturating_mul(4);
    match have {
        Some(h)
            if h[0] >= need[0]
                && h[1] >= need[1]
                && h[0] <= cap[0]
                && h[1] <= cap[1]
                && area(h) <= limit =>
        {
            h
        }
        Some(h) if area(h) <= limit => {
            let grown = [0, 1].map(|k| {
                if h[k] < need[k] {
                    h[k].saturating_mul(2).max(need[k]).min(cap[k])
                } else {
                    h[k].min(cap[k])
                }
            });
            if area(grown) <= limit { grown } else { need }
        }
        _ => need,
    }
}

fn reduced_extent(size: [f32; 2], sigma: f32) -> [f32; 2] {
    let reduction = (sigma.clamp(0.001, MAX_SIGMA) / 3.0).clamp(1.0, 8.0);
    size.map(|v| (v / reduction).ceil())
}

pub struct Scratch {
    /// Owning layer texture bucket dimensions (`[width, height]`).
    pub source_size: [u32; 2],
    pub texture: wgpu::Texture,
    pub view: wgpu::TextureView,
    /// Secondary reduced-resolution work target; allocated only in `Mode::Reduced` and dropped on
    /// return to `Mode::Direct`.
    pub work: Option<(wgpu::Texture, wgpu::TextureView, wgpu::BindGroup)>,
    pub uniforms: [wgpu::Buffer; 4],
    /// `[0]` reads the owning layer `source` (pass 0); `[1]` reads `self.view` (pass 1); `[2]`
    /// reads `self.view` for reduced reconstruction (pass 3).
    pub bindings: [wgpu::BindGroup; 3],
    pub additive: bool,
    pub mode: Mode,
    /// Set by `forget_uniforms`: the next `prepare` writes even when nothing changed.
    pub stale: bool,
    #[cfg(any(test, feature = "test-hooks"))]
    pub uniform_writes: usize,
}

/// How a blur runs, and the inputs its uniforms were written for.
#[derive(Clone, Copy)]
pub enum Mode {
    /// Nothing prepared yet: the next `prepare` writes whatever it is given.
    Unprepared,
    /// Two passes: horizontal into `view`, vertical into the destination, at `size`.
    Direct { size: [f32; 2], sigma: f32 },
    /// Four passes through `reduced`: downsample, blur, blur back up, then reconstruct at `size`.
    Reduced { size: [f32; 2], reduced: [f32; 2], sigma: f32 },
}

impl Mode {
    /// Whether `prepare` can leave the uniforms this mode wrote alone.
    #[inline]
    pub fn matches(&self, size: [f32; 2], sigma: f32) -> bool {
        match self {
            Mode::Unprepared => false,
            Mode::Direct { size: s, sigma: g } | Mode::Reduced { size: s, sigma: g, .. } => *s == size && *g == sigma,
        }
    }

    pub fn passes(&self) -> usize { if matches!(self, Mode::Reduced { .. }) { 4 } else { 2 } }
}

/// The pass's shader (`layer_blur.wgsl`).
pub const WGSL: &str = super::uber_wgsl::LAYER_BLUR;

/// Each pipeline's `MODE` and `ADDITIVE` overrides, in `Pipeline::pipelines`' order.
pub const MODES: [(f64, f64); 5] = [
    (shader_consts::LAYER_BLUR_MODE_BLUR as f64, 0.0),
    (shader_consts::LAYER_BLUR_MODE_BLUR as f64, 1.0),
    (shader_consts::LAYER_BLUR_MODE_PREFILTER as f64, 0.0),
    (shader_consts::LAYER_BLUR_MODE_PREFILTER as f64, 1.0),
    (shader_consts::LAYER_BLUR_MODE_RECONSTRUCT as f64, 0.0),
];

impl Pipeline {
    /// The pipelines for layers of `format` (`Renderer::layer_format`), reusing the per-device cache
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
    pub fn new_uncached(device: &wgpu::Device, format: wgpu::TextureFormat) -> Self {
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
            super::pipelines::fullscreen::fullscreen_pipeline(
                device,
                super::pipelines::fullscreen::FullscreenPipeline::new(
                    "layer gaussian", &pipeline_layout, vertex, fragments[i], format,
                ).constants(if overrides { constants.as_slice() } else { &[] }),
            )
        });
        #[cfg(target_os = "windows")]
        let precompiled = super::dxbc::layer_blur(device, WGSL, |m| make(&m[0], &[&m[1], &m[2], &m[3], &m[4], &m[5]], false));
        #[cfg(not(target_os = "windows"))]
        let precompiled = None;
        #[allow(clippy::unnecessary_literal_unwrap, reason = "off Windows there is no precompiled bytecode, so the option is a literal None")]
        let pipelines = precompiled.unwrap_or_else(|| {
            crate::dxbc::release_vulkan_ir_after(|| {
                let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("layer gaussian"), source: wgpu::ShaderSource::Wgsl(WGSL.into()) });
                make(&shader, &[&shader; 5], true)
            })
        });
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("gaussian linear taps"), mag_filter: wgpu::FilterMode::Linear, min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        Self { format, pipelines, layout, sampler }
    }

    fn make_texture(&self, device: &wgpu::Device, label: &'static str, size: [u32; 2]) -> (wgpu::Texture, wgpu::TextureView) {
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some(label),
            size: wgpu::Extent3d { width: size[0], height: size[1], depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: self.format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        let view = texture.create_view(&Default::default());
        (texture, view)
    }

    fn bind_input(&self, device: &wgpu::Device, label: &'static str, view: &wgpu::TextureView, uniform: &wgpu::Buffer) -> wgpu::BindGroup {
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some(label),
            layout: &self.layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(view) },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(&self.sampler) },
                wgpu::BindGroupEntry { binding: 2, resource: uniform.as_entire_binding() },
            ],
        })
    }

    pub fn scratch(&self, device: &wgpu::Device, source: &wgpu::Texture, size: [f32; 2], sigma: f32) -> Scratch {
        let source_size = [source.width(), source.height()];
        let initial = work_target_size(None, reduced_extent(size, sigma), source_size);
        let (texture, view) = self.make_texture(device, "layer gaussian scratch", initial);
        let input = source.create_view(&Default::default());
        let uniforms = std::array::from_fn(|_| device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("gaussian taps"), size: std::mem::size_of::<Uniforms>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false,
        }));
        let bindings = [
            self.bind_input(device, "gaussian input", &input, &uniforms[0]),
            self.bind_input(device, "gaussian input", &view, &uniforms[1]),
            self.bind_input(device, "gaussian input", &view, &uniforms[3]),
        ];
        Scratch { source_size, texture, view, uniforms, bindings, work: None, additive: false, mode: Mode::Unprepared,
            stale: false, #[cfg(any(test, feature = "test-hooks"))] uniform_writes: 0 }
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
                    _ => (destination, &scratch.bindings[2], size),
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
        super::residency::texture_logical_bytes(&self.texture)
            .saturating_add(self.work.as_ref().map_or(0, |(t, _, _)| super::residency::texture_logical_bytes(t)))
    }
    pub fn allocations(&self) -> u32 { 1 + u32::from(self.work.is_some()) }
    pub fn uniform_bytes(&self) -> u64 {
        self.uniforms.iter().fold(0u64, |acc, b| acc.saturating_add(b.size()))
    }
    pub fn uniform_allocations(&self) -> u32 { self.uniforms.len() as u32 }
    pub fn passes(&self) -> usize { self.mode.passes() }

    /// Makes the next `prepare` write the uniforms again.
    pub fn forget_uniforms(&mut self) { self.stale = true; }

    #[inline]
    pub fn prepare(
        &mut self,
        device: &wgpu::Device,
        pipeline: &Pipeline,
        staging: &rune_staging::Staging,
        size: [f32; 2],
        sigma: f32,
        additive: bool,
    ) -> u32 {
        let sigma = sigma.clamp(0.001, MAX_SIGMA);
        if !self.stale && self.additive == additive && self.mode.matches(size, sigma) {
            return 0;
        }
        self.prepare_miss_cold(device, pipeline, staging, size, sigma, additive)
    }

    #[cold]
    #[inline(never)]
    fn prepare_miss_cold(
        &mut self,
        device: &wgpu::Device,
        pipeline: &Pipeline,
        staging: &rune_staging::Staging,
        size: [f32; 2],
        sigma: f32,
        additive: bool,
    ) -> u32 {
        let reduced = reduced_extent(size, sigma);
        let next = if reduced != size {
            Mode::Reduced { size, reduced, sigma }
        } else {
            Mode::Direct { size, sigma }
        };
        let mut allocations = 0u32;
        let primary_have = [self.texture.width(), self.texture.height()];
        let primary_want = work_target_size(Some(primary_have), reduced, self.source_size);
        if primary_want != primary_have {
            let (texture, view) = pipeline.make_texture(device, "layer gaussian scratch", primary_want);
            self.bindings[1] = pipeline.bind_input(device, "gaussian input", &view, &self.uniforms[1]);
            self.bindings[2] = pipeline.bind_input(device, "gaussian input", &view, &self.uniforms[3]);
            self.texture = texture;
            self.view = view;
            allocations += 1;
        }
        match next {
            Mode::Reduced { reduced, .. } => {
                let work_have = self.work.as_ref().map(|(t, _, _)| [t.width(), t.height()]);
                let work_want = work_target_size(work_have, reduced, self.source_size);
                if work_have != Some(work_want) {
                    let (texture, view) = pipeline.make_texture(device, "gaussian reduced work", work_want);
                    let bind = pipeline.bind_input(device, "gaussian reduced input", &view, &self.uniforms[2]);
                    self.work = Some((texture, view, bind));
                    allocations += 1;
                }
            }
            Mode::Direct { .. } | Mode::Unprepared => {
                self.work = None;
            }
        }
        self.mode = next;
        self.additive = additive;
        self.stale = false;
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
            #[cfg(any(test, feature = "test-hooks"))] { self.uniform_writes += 1; }
        }
        allocations
    }
}

fn kernel(sigma: f32) -> Uniforms {
    let radius = (3.0 * sigma).ceil() as usize;
    let weight = |x: usize| {
        let d = x as f32 / sigma;
        (-0.5 * d * d).exp()
    };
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
