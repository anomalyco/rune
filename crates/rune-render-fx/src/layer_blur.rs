//! Separable premultiplied Gaussian. Wider kernels use continuously scaled intermediate
//! resolution; the final reconstruction returns to the layer so composite bindings stay stable.
use bytemuck::Zeroable;

use super::effect_warm::DevicePipelineCacheFxExt;
use super::instance::shader_consts;

pub const MAX_SIGMA: f32 = rune_paint::MAX_LAYER_BLUR_SIGMA;
#[inline]
pub fn sigma(value: f32) -> f32 { rune_paint::layer_blur_sigma(value) }
const TAPS: usize = shader_consts::LAYER_BLUR_TAPS; // centre + ceil(3 * MAX_SIGMA / 2) pairs; padded for Pod arrays

#[repr(C)]
#[derive(Clone, Copy)]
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
crate::pod::impl_pod_zeroable!(Uniforms { meta: [f32; 4], mapping: [f32; 4], taps: [[f32; 4]; TAPS] });

#[derive(Clone)]
pub struct Pipeline {
    pub format: rune_gpu::TextureFormat,
    pub pipelines: [rune_gpu::RenderPipeline; 5],
    pub layout: rune_gpu::BindGroupLayout,
    pub sampler: rune_gpu::Sampler,
}

/// Allocates a single-mip 2D renderable+sampleable scratch texture and its default view.
pub(crate) fn make_scratch_texture(
    device: &rune_gpu::Device,
    format: rune_gpu::TextureFormat,
    label: &'static str,
    size: [u32; 2],
) -> (rune_staging::OwnedTexture, rune_gpu::TextureView) {
    let texture = rune_staging::OwnedTexture::from(device.create_texture(&rune_gpu::TextureDescriptor {
        label: Some(label),
        size: rune_gpu::Extent3d { width: size[0], height: size[1], depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: rune_gpu::TextureDimension::D2,
        format,
        usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT | rune_gpu::TextureUsages::TEXTURE_BINDING,
        view_formats: &[],
    }));
    let view = texture.create_view(&Default::default());
    (texture, view)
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

#[inline]
fn clamp_sigma(sigma: f32) -> f32 {
    if sigma.is_nan() { 0.001 } else { sigma.clamp(0.001, MAX_SIGMA) }
}

#[inline]
fn axis_scale(size: [f32; 2], reduced: [f32; 2]) -> [f32; 2] {
    [0, 1].map(|axis| {
        let s = size[axis] / reduced[axis];
        if s.is_finite() { s.max(1.0) } else { 1.0 }
    })
}

pub(crate) fn reduced_extent(size: [f32; 2], sigma: f32) -> [f32; 2] {
    let reduction = (clamp_sigma(sigma) / 3.0).clamp(1.0, 8.0);
    size.map(|v| (v / reduction).ceil())
}

#[inline]
fn bump_gen(generation: &mut u64) {
    *generation = generation.wrapping_add(1);
    if *generation == 0 {
        *generation = 1;
    }
}

/// Shared intermediate scratch textures reused sequentially across all blurred layers encoded in
/// a frame. Each blurred layer finishes by writing back into its own target before the next layer
/// runs, so at most one primary scratch (and one reduced work target when any active blur in the
/// frame uses `Mode::Reduced`) is live regardless of how many layers blur concurrently.
#[derive(Default)]
pub struct ScratchPool {
    primary: Option<(rune_staging::OwnedTexture, rune_gpu::TextureView)>,
    primary_gen: u64,
    work: Option<(rune_staging::OwnedTexture, rune_gpu::TextureView)>,
    work_gen: u64,
}

impl ScratchPool {
    pub fn bytes(&self) -> u64 {
        self.primary
            .as_ref()
            .map_or(0, |(t, _)| super::residency::texture_logical_bytes(t))
            .saturating_add(
                self.work
                    .as_ref()
                    .map_or(0, |(t, _)| super::residency::texture_logical_bytes(t)),
            )
    }

    pub fn allocations(&self) -> u32 {
        u32::from(self.primary.is_some()) + u32::from(self.work.is_some())
    }

    pub fn is_empty(&self) -> bool {
        self.primary.is_none() && self.work.is_none()
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub fn primary_size(&self) -> Option<[u32; 2]> {
        self.primary.as_ref().map(|(t, _)| [t.width(), t.height()])
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub fn work_size(&self) -> Option<[u32; 2]> {
        self.work.as_ref().map(|(t, _)| [t.width(), t.height()])
    }

    #[inline]
    pub fn primary_texture(&self) -> Option<&rune_gpu::Texture> {
        self.primary.as_ref().map(|(t, _)| t.as_ref())
    }

    #[inline]
    pub fn primary_view(&self) -> Option<&rune_gpu::TextureView> {
        self.primary.as_ref().map(|(_, v)| v)
    }

    #[inline]
    pub fn primary_gen(&self) -> u64 {
        self.primary_gen
    }

    #[inline]
    pub fn primary_extent(&self) -> Option<[u32; 2]> {
        self.primary.as_ref().map(|(t, _)| [t.width(), t.height()])
    }

    #[inline]
    pub fn work_gen(&self) -> u64 {
        self.work_gen
    }

    #[inline]
    pub fn work_extent(&self) -> Option<[u32; 2]> {
        self.work.as_ref().map(|(t, _)| [t.width(), t.height()])
    }

    #[inline]
    pub fn work_texture(&self) -> Option<&rune_gpu::Texture> {
        self.work.as_ref().map(|(t, _)| t.as_ref())
    }

    #[inline]
    pub fn work_view(&self) -> Option<&rune_gpu::TextureView> {
        self.work.as_ref().map(|(_, v)| v)
    }

    /// Drops both shared scratch textures and invalidates cached per-layer pool generations.
    pub fn release(&mut self) {
        if self.primary.take().is_some() {
            bump_gen(&mut self.primary_gen);
        }
        if self.work.take().is_some() {
            bump_gen(&mut self.work_gen);
        }
    }

    /// Ensures the shared primary scratch (and reduced work scratch when `work_need` is `Some`)
    /// covers the maximum extent needed by all blurring layers in the current frame, dropping
    /// `work` when every active blur runs in `Mode::Direct`. Returns `(allocations, invalidated)`
    /// where `invalidated` is `true` whenever `primary` or `work` was replaced or dropped.
    pub fn prepare(
        &mut self,
        device: &rune_gpu::Device,
        pipeline: &Pipeline,
        primary_need: [f32; 2],
        primary_cap: [u32; 2],
        work_need: Option<([f32; 2], [u32; 2])>,
    ) -> (u32, bool) {
        self.prepare_for_format(device, pipeline.format, primary_need, primary_cap, work_need)
    }

    /// Like [`Self::prepare`], accepting `format` directly so sibling passes (such as
    /// [`crate::render_effect::RenderEffectPass`]) can share this pool without building a
    /// `layer_blur::Pipeline`. Reallocates and bumps the generation if `format` changes.
    pub fn prepare_for_format(
        &mut self,
        device: &rune_gpu::Device,
        format: rune_gpu::TextureFormat,
        primary_need: [f32; 2],
        primary_cap: [u32; 2],
        work_need: Option<([f32; 2], [u32; 2])>,
    ) -> (u32, bool) {
        let mut allocations = 0u32;
        let mut invalidated = false;
        let primary_have = self
            .primary
            .as_ref()
            .filter(|(t, _)| t.format() == format)
            .map(|(t, _)| [t.width(), t.height()]);
        let primary_want = work_target_size(primary_have, primary_need, primary_cap);
        if primary_have != Some(primary_want) {
            self.primary = Some(make_scratch_texture(device, format, "layer gaussian scratch", primary_want));
            bump_gen(&mut self.primary_gen);
            allocations += 1;
            invalidated = true;
        }
        match work_need {
            Some((need, cap)) => {
                let work_have = self
                    .work
                    .as_ref()
                    .filter(|(t, _)| t.format() == format)
                    .map(|(t, _)| [t.width(), t.height()]);
                let work_want = work_target_size(work_have, need, cap);
                if work_have != Some(work_want) {
                    self.work = Some(make_scratch_texture(device, format, "gaussian reduced work", work_want));
                    bump_gen(&mut self.work_gen);
                    allocations += 1;
                    invalidated = true;
                }
            }
            None => {
                if self.work.take().is_some() {
                    bump_gen(&mut self.work_gen);
                    invalidated = true;
                }
            }
        }
        (allocations, invalidated)
    }

    /// Whether `scratch`'s cached bind groups match the textures currently resident in this pool.
    #[inline]
    pub fn ready_for(&self, scratch: &Scratch) -> bool {
        if self.primary.is_none()
            || scratch.primary_binds.is_none()
            || scratch.primary_gen != self.primary_gen
        {
            return false;
        }
        match scratch.mode {
            Mode::Reduced { .. } => {
                self.work.is_some()
                    && scratch.work_bind.is_some()
                    && scratch.work_gen == self.work_gen
            }
            Mode::Direct { .. } => true,
            Mode::Unprepared => false,
        }
    }
}

/// Number of packed pass-uniform slots (`Direct` uses `0..2`; `Reduced` uses `0..4`).
pub(crate) const UNIFORM_SLOTS: usize = 4;

/// Minimum uniform-offset alignment (bytes) matching DX12 CBV and WebGPU baseline limits.
pub(crate) const MIN_UNIFORM_ALIGN: u32 = 256;

/// Rounds `size` up to a power-of-two uniform-offset alignment of at least [`MIN_UNIFORM_ALIGN`],
/// guarding against zero `min_uniform_align`.
#[inline]
pub(crate) const fn packed_uniform_stride(size: u64, min_uniform_align: u32) -> u64 {
    let min = (if min_uniform_align < MIN_UNIFORM_ALIGN { MIN_UNIFORM_ALIGN } else { min_uniform_align }) as u64;
    size.next_multiple_of(min.next_power_of_two())
}

/// Byte offset of `slot` inside a packed uniform buffer with `stride`.
#[inline]
pub(crate) const fn uniform_slot_offset(slot: usize, stride: u64) -> u64 {
    (slot as u64) * stride
}

pub struct Scratch {
    /// Single packed uniform buffer holding [`UNIFORM_SLOTS`] aligned [`Uniforms`] slices.
    pub uniforms: rune_staging::OwnedBuffer,
    uniform_stride: u64,
    /// Pass-0 input bind group reading the owning layer `source`.
    source_bind: rune_gpu::BindGroup,
    /// Pass-1 and pass-3 input bind groups reading `ScratchPool::primary`. Cleared when the
    /// target parks or `ScratchPool` releases so dropped scratch textures are never pinned in VRAM.
    primary_binds: Option<[rune_gpu::BindGroup; 2]>,
    /// Generation of `ScratchPool::primary` that `primary_binds` were built against.
    primary_gen: u64,
    /// Pass-2 input bind group reading `ScratchPool::work` in `Mode::Reduced`.
    work_bind: Option<rune_gpu::BindGroup>,
    /// Generation of `ScratchPool::work` that `work_bind` was built against.
    work_gen: u64,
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
pub const WGSL: &str = super::fx_wgsl::LAYER_BLUR;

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
    pub fn new(device: &rune_gpu::Device, format: rune_gpu::TextureFormat) -> Self {
        super::layers::register_layer_effects();
        let precompiled = super::pipelines::cache::pass_precompiled();
        let cache = (format != rune_gpu::TextureFormat::Rgba8Snorm)
            .then(|| super::pipelines::cache::for_device(device))
            .flatten();
        if let Some(cached) = cache.as_ref().and_then(|c| c.get_layer_blur(format, precompiled)) {
            return cached;
        }
        let built = Self::new_uncached_inner(device, format);
        if let Some(c) = &cache {
            c.put_layer_blur(format, precompiled, built.clone());
        }
        built
    }

    /// Builds fresh layer-blur pipelines for `format` without consulting or updating the cache.
    pub fn new_uncached(device: &rune_gpu::Device, format: rune_gpu::TextureFormat) -> Self {
        super::layers::register_layer_effects();
        Self::new_uncached_inner(device, format)
    }

    /// Internal non-registering builder wired behind `LAYER_SHADER_EFFECTS_HOOK` so `breaker.rs`
    /// never statically references `register_layer_effects()` in binaries without layer blur.
    pub(crate) fn new_uncached_inner(device: &rune_gpu::Device, format: rune_gpu::TextureFormat) -> Self {
        let layout = device.create_bind_group_layout(&rune_gpu::BindGroupLayoutDescriptor {
            label: Some("gaussian inputs"), entries: &[
                rune_gpu::BindGroupLayoutEntry { binding: 0, visibility: rune_gpu::ShaderStages::FRAGMENT,
                    ty: rune_gpu::BindingType::Texture { sample_type: rune_gpu::TextureSampleType::Float { filterable: true },
                        view_dimension: rune_gpu::TextureViewDimension::D2, multisampled: false }, count: None },
                rune_gpu::BindGroupLayoutEntry { binding: 1, visibility: rune_gpu::ShaderStages::FRAGMENT,
                    ty: rune_gpu::BindingType::Sampler(rune_gpu::SamplerBindingType::Filtering), count: None },
                rune_gpu::BindGroupLayoutEntry { binding: 2, visibility: rune_gpu::ShaderStages::FRAGMENT,
                    ty: rune_gpu::BindingType::Buffer { ty: rune_gpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None }, count: None },
            ],
        });
        let pipeline_layout = device.create_pipeline_layout(&rune_gpu::PipelineLayoutDescriptor {
            label: Some("gaussian"), bind_group_layouts: &[Some(&layout)], immediate_size: 0,
        });
        // One pipeline per `MODES` entry: from WGSL, its `MODE` and `ADDITIVE` overrides set here; from
        // DX12 bytecode (`fragments[i]`), compiled in by regen_dxbc.
        let make = |vertex: &rune_gpu::ShaderModule, fragments: &[&rune_gpu::ShaderModule; 5], overrides: bool| std::array::from_fn(|i| {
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
            let shader = device.create_shader_module(rune_gpu::ShaderModuleDescriptor { label: Some("layer gaussian"), source: rune_gpu::ShaderSource::Wgsl(WGSL.into()) });
            make(&shader, &[&shader; 5], true)
        });
        let sampler = device.create_sampler(&rune_gpu::SamplerDescriptor {
            label: Some("gaussian linear taps"), mag_filter: rune_gpu::FilterMode::Linear, min_filter: rune_gpu::FilterMode::Linear,
            ..Default::default()
        });
        Self { format, pipelines, layout, sampler }
    }

    // Scratch allocation is shared via `make_scratch_texture`.

    fn bind_input(
        &self,
        device: &rune_gpu::Device,
        label: &'static str,
        view: &rune_gpu::TextureView,
        uniform: &rune_gpu::Buffer,
        offset: u64,
    ) -> rune_gpu::BindGroup {
        device.create_bind_group(&rune_gpu::BindGroupDescriptor {
            label: Some(label),
            layout: &self.layout,
            entries: &[
                rune_gpu::BindGroupEntry { binding: 0, resource: rune_gpu::BindingResource::TextureView(view) },
                rune_gpu::BindGroupEntry { binding: 1, resource: rune_gpu::BindingResource::Sampler(&self.sampler) },
                rune_gpu::BindGroupEntry {
                    binding: 2,
                    resource: rune_gpu::BindingResource::Buffer(rune_gpu::BufferBinding {
                        buffer: uniform,
                        offset,
                        size: std::num::NonZeroU64::new(std::mem::size_of::<Uniforms>() as u64),
                    }),
                },
            ],
        })
    }

    pub fn scratch(&self, device: &rune_gpu::Device, source: &rune_gpu::Texture, pool: &ScratchPool) -> Scratch {
        let primary_view = pool.primary_view().expect("blur scratch pool prepared before Scratch::new");
        let input = source.create_view(&Default::default());
        let uniform_stride = packed_uniform_stride(
            std::mem::size_of::<Uniforms>() as u64,
            device.limits().min_uniform_buffer_offset_alignment,
        );
        let uniforms = rune_staging::OwnedBuffer::from(device.create_buffer(&rune_gpu::BufferDescriptor {
            label: Some("gaussian taps"), size: (UNIFORM_SLOTS as u64) * uniform_stride,
            usage: rune_gpu::BufferUsages::UNIFORM | rune_gpu::BufferUsages::COPY_DST, mapped_at_creation: false,
        }));
        let source_bind = self.bind_input(device, "gaussian input", &input, &uniforms, 0);
        let primary_binds = Some([
            self.bind_input(device, "gaussian input", primary_view, &uniforms, uniform_slot_offset(1, uniform_stride)),
            self.bind_input(device, "gaussian input", primary_view, &uniforms, uniform_slot_offset(3, uniform_stride)),
        ]);
        Scratch {
            uniforms,
            uniform_stride,
            source_bind,
            primary_binds,
            primary_gen: pool.primary_gen,
            work_bind: None,
            work_gen: 0,
            additive: false,
            mode: Mode::Unprepared,
            stale: false,
            #[cfg(any(test, feature = "test-hooks"))]
            uniform_writes: 0,
        }
    }

    pub fn encode(
        &self,
        encoder: &mut rune_gpu::CommandEncoder,
        scratch: &Scratch,
        pool: &ScratchPool,
        destination: &rune_gpu::TextureView,
    ) {
        let (size, reduced) = match scratch.mode {
            Mode::Unprepared => return,
            Mode::Direct { size, .. } => (size, None),
            Mode::Reduced { size, reduced, .. } => (size, Some(reduced)),
        };
        let primary_view = pool.primary_view().expect("a prepared blur requires a primary scratch texture");
        let primary_binds = scratch
            .primary_binds
            .as_ref()
            .expect("a prepared blur binds its primary scratch texture");
        let work = reduced.map(|_| {
            (
                pool.work_view().expect("a reduced blur requires a work scratch texture"),
                scratch.work_bind.as_ref().expect("a reduced blur binds its work target"),
            )
        });
        for axis in 0..if reduced.is_some() { 4 } else { 2 } {
            let (view, bind, at) = match (reduced, work) {
                (Some(reduced), Some((work_view, work_bind))) => match axis {
                    0 => (primary_view, &scratch.source_bind, reduced),
                    1 => (work_view, &primary_binds[0], reduced),
                    2 => (primary_view, work_bind, reduced),
                    _ => (destination, &primary_binds[1], size),
                },
                _ => (
                    if axis == 0 { primary_view } else { destination },
                    if axis == 0 { &scratch.source_bind } else { &primary_binds[0] },
                    size,
                ),
            };
            let mut pass = encoder.begin_render_pass(&rune_gpu::RenderPassDescriptor {
                label: Some("layer gaussian axis"),
                color_attachments: &[Some(rune_gpu::RenderPassColorAttachment { view, depth_slice: None, resolve_target: None,
                    ops: rune_gpu::Operations { load: rune_gpu::LoadOp::Clear(rune_gpu::Color::TRANSPARENT), store: rune_gpu::StoreOp::Store } })],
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
    pub fn uniform_bytes(&self) -> u64 { self.uniforms.size() }
    pub fn uniform_allocations(&self) -> u32 { 1 }
    pub fn passes(&self) -> usize { self.mode.passes() }

    /// Makes the next `prepare` write the uniforms again.
    pub fn forget_uniforms(&mut self) { self.stale = true; }

    /// Drops cached bind groups referencing `ScratchPool` textures (`primary` and `work`) so
    /// released scratch textures are never retained in VRAM.
    #[inline]
    pub fn clear_pool_bindings(&mut self) {
        self.primary_binds = None;
        self.primary_gen = 0;
        self.work_bind = None;
        self.work_gen = 0;
    }

    /// Drops any `ScratchPool` bind group whose generation no longer matches `pool` (or whose
    /// backing pool texture was released).
    #[inline]
    pub fn clear_stale_pool_bindings(&mut self, pool: &ScratchPool) {
        if pool.primary.is_none() || self.primary_gen != pool.primary_gen {
            self.primary_binds = None;
            self.primary_gen = 0;
        }
        if pool.work.is_none() || self.work_gen != pool.work_gen {
            self.work_bind = None;
            self.work_gen = 0;
        }
    }

    /// Test-only: whether this scratch holds any bind group referencing `ScratchPool` textures.
    #[cfg(any(test, feature = "test-hooks"))]
    #[inline]
    pub fn has_pool_bindings(&self) -> bool {
        self.primary_binds.is_some() || self.work_bind.is_some()
    }

    #[inline]
    pub fn prepare(
        &mut self,
        device: &rune_gpu::Device,
        pipeline: &Pipeline,
        staging: &rune_staging::Staging,
        pool: &ScratchPool,
        size: [f32; 2],
        sigma: f32,
        additive: bool,
    ) {
        let sigma = clamp_sigma(sigma);
        if self.stale || self.additive != additive || !self.mode.matches(size, sigma) {
            self.prepare_uniforms_cold(staging, size, sigma, additive);
        }
        self.sync_pool_bindings(device, pipeline, pool);
    }

    #[inline]
    fn sync_pool_bindings(&mut self, device: &rune_gpu::Device, pipeline: &Pipeline, pool: &ScratchPool) {
        let want_work = matches!(self.mode, Mode::Reduced { .. });
        if self.primary_binds.is_some()
            && self.primary_gen == pool.primary_gen
            && (!want_work || (self.work_bind.is_some() && self.work_gen == pool.work_gen))
            && (want_work || self.work_bind.is_none())
        {
            return;
        }
        self.sync_pool_bindings_cold(device, pipeline, pool, want_work);
    }

    #[cold]
    #[inline(never)]
    fn sync_pool_bindings_cold(
        &mut self,
        device: &rune_gpu::Device,
        pipeline: &Pipeline,
        pool: &ScratchPool,
        want_work: bool,
    ) {
        if self.primary_binds.is_none() || self.primary_gen != pool.primary_gen {
            let view = pool.primary_view().expect("blur scratch pool primary texture prepared");
            self.primary_binds = Some([
                pipeline.bind_input(device, "gaussian input", view, &self.uniforms, uniform_slot_offset(1, self.uniform_stride)),
                pipeline.bind_input(device, "gaussian input", view, &self.uniforms, uniform_slot_offset(3, self.uniform_stride)),
            ]);
            self.primary_gen = pool.primary_gen;
        }
        if want_work {
            if self.work_bind.is_none() || self.work_gen != pool.work_gen {
                let view = pool.work_view().expect("blur scratch pool work texture prepared");
                self.work_bind = Some(pipeline.bind_input(device, "gaussian reduced input", view, &self.uniforms, uniform_slot_offset(2, self.uniform_stride)));
                self.work_gen = pool.work_gen;
            }
        } else {
            self.work_bind = None;
            self.work_gen = 0;
        }
    }

    #[cold]
    #[inline(never)]
    fn prepare_uniforms_cold(
        &mut self,
        staging: &rune_staging::Staging,
        size: [f32; 2],
        sigma: f32,
        additive: bool,
    ) {
        let reduced = reduced_extent(size, sigma);
        self.mode = if reduced != size {
            Mode::Reduced { size, reduced, sigma }
        } else {
            Mode::Direct { size, sigma }
        };
        self.additive = additive;
        self.stale = false;
        let (passes, reduced) = match self.mode {
            Mode::Reduced { reduced, .. } => (4, reduced),
            _ => (2, size),
        };
        let scale = axis_scale(size, reduced);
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
            let mut u = kernel((sigma * sigma - variance).max(0.0).sqrt() / scale[axis]);
            u.meta = [input[0], input[1], mode as f32, u.meta[3]];
            u.mapping = match mode {
                shader_consts::LAYER_BLUR_MODE_PREFILTER => [scale[0], scale[1], 0.0, 0.0],
                shader_consts::LAYER_BLUR_MODE_RECONSTRUCT => [1.0 / scale[0], 1.0 / scale[1], 0.0, 0.0],
                _ => [1.0, 1.0, 0.0, 0.0],
            };
            staging.write_buffer(&self.uniforms, uniform_slot_offset(pass, self.uniform_stride), bytemuck::bytes_of(&u));
            #[cfg(any(test, feature = "test-hooks"))] { self.uniform_writes += 1; }
        }
    }
}

fn kernel(sigma: f32) -> Uniforms {
    let sigma = clamp_sigma(sigma);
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
        if count >= TAPS {
            break;
        }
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

#[cfg(test)]
mod tests {
    use super::{MAX_SIGMA, TAPS, axis_scale, kernel, reduced_extent};

    #[test]
    fn kernel_clamps_sigma_and_bounds_tap_count() {
        let max_u = kernel(MAX_SIGMA);
        for sigma in [f32::INFINITY, 1e30, 128.003, MAX_SIGMA * 4.0] {
            let u = kernel(sigma);
            let count = u.meta[3] as usize;
            assert!((1..=TAPS).contains(&count));
            assert_eq!(u.meta[3], max_u.meta[3]);
            assert_eq!(u.taps[0], max_u.taps[0]);
        }
        for sigma in [f32::NEG_INFINITY, f32::NAN, -10.0, 0.0] {
            let u = kernel(sigma);
            let count = u.meta[3] as usize;
            assert!((1..=TAPS).contains(&count));
            for tap in &u.taps[..count] {
                assert!(tap[0].is_finite() && tap[1].is_finite());
            }
        }
    }

    #[test]
    fn axis_scale_clamps_subpixel_and_non_finite_extents() {
        for size in [[0.5, 100.0], [1e-30, 100.0], [0.0, 0.0], [f32::NAN, f32::INFINITY]] {
            let reduced = reduced_extent(size, 64.0);
            let scale = axis_scale(size, reduced);
            for s in scale {
                assert!(s.is_finite() && s >= 1.0, "size={size:?} reduced={reduced:?} scale={scale:?}");
            }
        }
    }
}
