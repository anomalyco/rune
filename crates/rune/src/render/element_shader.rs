//! GPU pipeline cache, uniform ABI, and offscreen scratch pass for per-element custom WGSL
//! fragment shaders (`El::shader`).
use std::mem::{offset_of, size_of};
use std::num::NonZeroU64;

use bytemuck::{Pod, Zeroable};

use crate::el::ShaderSpec;

#[cfg(test)]
#[path = "element_shader_tests.rs"]
mod tests;

/// Sentinel placed in `Instance::params[3]` on a `Kind::Layer` marker that carries a custom
/// element shader (distinct from `0.0` plain layers and `1.0` `El::cache` layers).
pub(crate) const LAYER_SHADER_PARAM: f32 = 2.0;

/// Maximum number of compiled element-shader pipelines retained in the per-device and
/// per-renderer LRU caches.
pub(crate) const MAX_SHADER_PIPELINES: usize = 64;

/// WGSL prelude prepended before every caller-supplied element fragment shader.
pub const ELEMENT_SHADER_PRELUDE_WGSL: &str = r#"
struct RuneShaderUniforms {
    size: vec2<f32>,
    pixel_size: vec2<f32>,
    layer_offset: vec2<f32>,
    layer_size: vec2<f32>,
    scale: f32,
    time: f32,
    param_count: u32,
    srgb_blend: u32,
    params: array<vec4<f32>, 16>,
};

struct RuneShaderIn {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@group(0) @binding(0) var t_src: texture_2d<f32>;
@group(0) @binding(1) var s_src: sampler;
@group(0) @binding(2) var<uniform> u_rune: RuneShaderUniforms;

@vertex
fn rune_vs_main(@builtin(vertex_index) vi: u32) -> RuneShaderIn {
    let x = f32((vi << 1u) & 2u);
    let y = f32(vi & 2u);
    let layer_uv = vec2<f32>(x, 1.0 - y);
    let el_px = layer_uv * u_rune.layer_size + u_rune.layer_offset;
    let safe_size = max(u_rune.pixel_size, vec2<f32>(1.0));
    var out: RuneShaderIn;
    out.pos = vec4<f32>(x * 2.0 - 1.0, y * 2.0 - 1.0, 0.0, 1.0);
    out.uv = el_px / safe_size;
    return out;
}

fn rune_src_uv(uv: vec2<f32>) -> vec2<f32> {
    let tex_px = uv * u_rune.pixel_size - u_rune.layer_offset;
    let max_px = max(u_rune.layer_size - vec2<f32>(0.5), vec2<f32>(0.5));
    let clamped = clamp(tex_px, vec2<f32>(0.5), max_px);
    return clamped / vec2<f32>(textureDimensions(t_src));
}

fn rune_sample(uv: vec2<f32>) -> vec4<f32> {
    let tex_px = uv * u_rune.pixel_size - u_rune.layer_offset;
    if (tex_px.x < 0.0 || tex_px.y < 0.0 || tex_px.x > u_rune.layer_size.x || tex_px.y > u_rune.layer_size.y) {
        return vec4<f32>(0.0);
    }
    return textureSampleLevel(t_src, s_src, rune_src_uv(uv), 0.0);
}

fn rune_linear_to_srgb(x: vec3<f32>) -> vec3<f32> {
    let v = clamp(x, vec3<f32>(0.0), vec3<f32>(1.0));
    return select(1.055 * pow(v, vec3<f32>(1.0 / 2.4)) - 0.055, v * 12.92, v <= vec3<f32>(0.0031308));
}

fn rune_srgb_to_linear(x: vec3<f32>) -> vec3<f32> {
    let v = clamp(x, vec3<f32>(0.0), vec3<f32>(1.0));
    return select(pow((v + 0.055) / 1.055, vec3<f32>(2.4)), v / 12.92, v <= vec3<f32>(0.04045));
}

fn rune_to_srgb(c: vec4<f32>) -> vec4<f32> {
    if (c.a <= 0.0) {
        return vec4<f32>(0.0);
    }
    let straight = c.rgb / c.a;
    if (u_rune.srgb_blend != 0u) {
        return vec4<f32>(straight, c.a);
    }
    return vec4<f32>(rune_linear_to_srgb(straight), c.a);
}

fn rune_from_srgb(c: vec4<f32>) -> vec4<f32> {
    let a = clamp(c.a, 0.0, 1.0);
    if (u_rune.srgb_blend != 0u) {
        return vec4<f32>(clamp(c.rgb, vec3<f32>(0.0), vec3<f32>(1.0)) * a, a);
    }
    return vec4<f32>(rune_srgb_to_linear(c.rgb) * a, a);
}

fn rune_sample_srgb(uv: vec2<f32>) -> vec4<f32> {
    return rune_to_srgb(rune_sample(uv));
}

fn rune_param(index: u32) -> f32 {
    let clamped = min(index, 63u);
    let v = u_rune.params[clamped >> 2u];
    let lane = clamped & 3u;
    if (lane == 0u) { return v.x; }
    if (lane == 1u) { return v.y; }
    if (lane == 2u) { return v.z; }
    return v.w;
}
"#;

/// Uniform buffer ABI matching `RuneShaderUniforms` in [`ELEMENT_SHADER_PRELUDE_WGSL`].
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub(crate) struct UniformBlock {
    pub(crate) size: [f32; 2],
    pub(crate) pixel_size: [f32; 2],
    pub(crate) layer_offset: [f32; 2],
    pub(crate) layer_size: [f32; 2],
    pub(crate) scale: f32,
    pub(crate) time: f32,
    pub(crate) param_count: u32,
    pub(crate) srgb_blend: u32,
    pub(crate) params: [[f32; 4]; 16],
}

const _: () = {
    assert!(size_of::<UniformBlock>() == 304);
    assert!(offset_of!(UniformBlock, size) == 0);
    assert!(offset_of!(UniformBlock, pixel_size) == 8);
    assert!(offset_of!(UniformBlock, layer_offset) == 16);
    assert!(offset_of!(UniformBlock, layer_size) == 24);
    assert!(offset_of!(UniformBlock, scale) == 32);
    assert!(offset_of!(UniformBlock, time) == 36);
    assert!(offset_of!(UniformBlock, param_count) == 40);
    assert!(offset_of!(UniformBlock, params) == 48);
};

/// Resolved per-frame draw descriptor emitted by `RuntimeCore` for one `El::shader` layer.
#[derive(Clone, Debug)]
pub(crate) struct ElementShaderDraw {
    /// Index of the owning `Kind::Layer` instance in `RuntimeCore::instances`.
    pub(crate) layer_instance: u32,
    /// Content-addressed WGSL fragment shader specification.
    pub(crate) spec: ShaderSpec,
    /// Logical element size in points `[width, height]`.
    pub(crate) logical_size: [f32; 2],
    /// Element's own rect in window device pixels `[x, y, width, height]`.
    pub(crate) element_rect: [f32; 4],
    /// Effective device scale factor (device pixels per logical point).
    pub(crate) scale: f32,
    /// Elapsed runtime seconds when opt-in clock is enabled; `0.0` otherwise.
    pub(crate) time: f32,
    /// Resolved caller uniform scalars packed into 16 x `vec4<f32>`.
    pub(crate) params: [[f32; 4]; 16],
    /// Active `f32` scalar count (`0..=64`).
    pub(crate) param_count: u32,
    /// Bitwise hash of shader identity and all resolved uniform inputs, packed into the
    /// `Kind::Layer` marker's `uv` field so `Damage::plan` detects uniform/time updates.
    pub(crate) state_hash: u64,
}

impl ElementShaderDraw {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        layer_instance: u32,
        spec: ShaderSpec,
        logical_size: [f32; 2],
        element_rect: [f32; 4],
        scale: f32,
        time: f32,
        params: [[f32; 4]; 16],
        param_count: u32,
    ) -> Self {
        let state_hash = hash_draw_state(
            spec.content_hash(),
            logical_size,
            element_rect,
            scale,
            time,
            &params,
            param_count,
        );
        Self {
            layer_instance,
            spec,
            logical_size,
            element_rect,
            scale,
            time,
            params,
            param_count,
            state_hash,
        }
    }

    /// Translates the element rect in device pixels (used by isolated subtree captures and
    /// origin-translated scaled paints) so `layer_offset` and `state_hash` stay aligned with
    /// translated layer instances.
    pub(crate) fn translate(&mut self, dx: f32, dy: f32) {
        self.element_rect[0] += dx;
        self.element_rect[1] += dy;
        self.state_hash = hash_draw_state(
            self.spec.content_hash(),
            self.logical_size,
            self.element_rect,
            self.scale,
            self.time,
            &self.params,
            self.param_count,
        );
    }

    pub(crate) fn uniform_block(&self, layer_rect: [f32; 4], srgb_blend: bool) -> UniformBlock {
        UniformBlock {
            size: self.logical_size,
            pixel_size: [self.element_rect[2].max(1.0), self.element_rect[3].max(1.0)],
            layer_offset: [
                layer_rect[0] - self.element_rect[0],
                layer_rect[1] - self.element_rect[1],
            ],
            layer_size: [layer_rect[2].max(1.0), layer_rect[3].max(1.0)],
            scale: self.scale,
            time: self.time,
            param_count: self.param_count,
            srgb_blend: u32::from(srgb_blend),
            params: self.params,
        }
    }
}

fn hash_draw_state(
    spec_hash: u64,
    logical_size: [f32; 2],
    element_rect: [f32; 4],
    scale: f32,
    time: f32,
    params: &[[f32; 4]; 16],
    param_count: u32,
) -> u64 {
    use std::hash::Hasher;
    let mut h = rune_motion::Fx::default();
    h.write_u64(spec_hash);
    for v in logical_size { h.write_u32(v.to_bits()); }
    for v in element_rect { h.write_u32(v.to_bits()); }
    h.write_u32(scale.to_bits());
    h.write_u32(time.to_bits());
    h.write_u32(param_count);
    let active_vecs = (param_count as usize).div_ceil(4).min(16);
    for v in &params[..active_vecs] {
        for lane in v {
            h.write_u32(lane.to_bits());
        }
    }
    h.finish()
}

enum CompileState {
    Working(wgpu::RenderPipeline),
    Broken,
    #[cfg(target_arch = "wasm32")]
    Checking {
        pipeline: wgpu::RenderPipeline,
        answer: super::shader_check::Answer,
        device_cache: Option<super::pipelines::cache::WeakCache>,
    },
}

struct CacheEntry {
    hash: u64,
    last_used: u64,
    state: CompileState,
}

/// Bounded LRU pipeline cache for custom per-element WGSL fragment shaders.
pub(super) struct Cache {
    format: wgpu::TextureFormat,
    bind_layout: wgpu::BindGroupLayout,
    pipeline_layout: wgpu::PipelineLayout,
    sampler: wgpu::Sampler,
    entries: Vec<CacheEntry>,
    stamp: u64,
}

impl Cache {
    pub(super) fn new(device: &wgpu::Device, format: wgpu::TextureFormat) -> Self {
        let device_cache = super::pipelines::cache::for_device(device);
        let base = device_cache
            .as_ref()
            .and_then(|c| c.get_element_shader_base())
            .unwrap_or_else(|| {
                let base = build_base(device);
                if let Some(c) = &device_cache {
                    c.put_element_shader_base(base.clone());
                }
                base
            });
        Self {
            format,
            bind_layout: base.bind_layout,
            pipeline_layout: base.pipeline_layout,
            sampler: base.sampler,
            entries: Vec::new(),
            stamp: 0,
        }
    }

    fn insert_local(&mut self, hash: u64, stamp: u64, state: CompileState) {
        if self.entries.len() >= MAX_SHADER_PIPELINES
            && let Some((oldest, _)) = self.entries.iter().enumerate().min_by_key(|(_, e)| e.last_used)
        {
            self.entries.swap_remove(oldest);
        }
        self.entries.push(CacheEntry { hash, last_used: stamp, state });
    }

    /// Compiles or retrieves the cached pipeline for `spec`. Returns `Some(content_hash)` when
    /// validated and ready to encode, or `None` if compilation failed or is still pending on
    /// browser WebGPU (in which case the element draws unshaded).
    pub(super) fn prepare_pipeline(
        &mut self,
        device: &wgpu::Device,
        spec: &ShaderSpec,
        #[cfg(target_arch = "wasm32")] wake: &super::shader_check::WakeSlot,
    ) -> Option<u64> {
        self.poll_checks();
        self.stamp = self.stamp.wrapping_add(1);
        let stamp = self.stamp;
        let hash = spec.content_hash();

        if let Some(entry) = self.entries.iter_mut().find(|e| e.hash == hash) {
            entry.last_used = stamp;
            return matches!(entry.state, CompileState::Working(_)).then_some(hash);
        }

        let device_cache = super::pipelines::cache::for_device(device);
        let key = super::pipelines::cache::ElementShaderPipelineKey {
            content_hash: hash,
            format: self.format,
        };
        if let Some(pipeline) = device_cache
            .as_ref()
            .and_then(|c| c.get_element_shader_pipeline(key))
        {
            self.insert_local(hash, stamp, CompileState::Working(pipeline));
            return Some(hash);
        }

        #[cfg(target_arch = "wasm32")]
        let weak_cache = device_cache.as_ref().map(super::pipelines::cache::CacheHandle::downgrade);
        let state = compile_pipeline(
            device,
            &self.pipeline_layout,
            self.format,
            spec,
            #[cfg(target_arch = "wasm32")]
            wake,
            #[cfg(target_arch = "wasm32")]
            weak_cache,
        );
        let ok = if let CompileState::Working(ref pipeline) = state {
            if let Some(c) = &device_cache {
                c.put_element_shader_pipeline(key, pipeline.clone());
            }
            true
        } else {
            false
        };
        self.insert_local(hash, stamp, state);
        ok.then_some(hash)
    }

    /// Polls any async browser WebGPU validation checks, settling them into `Working` or `Broken`.
    pub(super) fn poll_checks(&mut self) -> bool {
        #[cfg(target_arch = "wasm32")]
        {
            let mut settled = false;
            for entry in &mut self.entries {
                let answer = match &entry.state {
                    CompileState::Checking { answer, .. } => {
                        answer.lock().unwrap_or_else(|e| e.into_inner()).take()
                    }
                    _ => None,
                };
                if let Some(error) = answer {
                    settled = true;
                    let prev = std::mem::replace(&mut entry.state, CompileState::Broken);
                    match (prev, error) {
                        (CompileState::Checking { pipeline, device_cache, .. }, None) => {
                            if let Some(cache) = device_cache.and_then(|w| w.upgrade()) {
                                cache.put_element_shader_pipeline(
                                    super::pipelines::cache::ElementShaderPipelineKey {
                                        content_hash: entry.hash,
                                        format: self.format,
                                    },
                                    pipeline.clone(),
                                );
                            }
                            entry.state = CompileState::Working(pipeline);
                        }
                        (_, Some(why)) => {
                            report_compile_error(&why);
                            entry.state = CompileState::Broken;
                        }
                        _ => {}
                    }
                }
            }
            settled
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            false
        }
    }

    pub(super) fn checking(&self) -> bool {
        #[cfg(target_arch = "wasm32")]
        {
            self.entries.iter().any(|e| matches!(e.state, CompileState::Checking { .. }))
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            false
        }
    }

    /// Allocates an offscreen input texture and uniform buffer matching `size` (the owning layer
    /// target's bucket size).
    pub(super) fn scratch(&self, device: &wgpu::Device, size: wgpu::Extent3d) -> Scratch {
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("element shader input"),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: self.format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = texture.create_view(&Default::default());
        let uniforms = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("element shader uniforms"),
            size: size_of::<UniformBlock>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("element shader bind group"),
            layout: &self.bind_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&self.sampler),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: uniforms.as_entire_binding(),
                },
            ],
        });
        Scratch {
            texture,
            view,
            uniforms,
            bind_group,
            pipeline_hash: None,
            size: [0.0; 2],
            last_key: None,
        }
    }

    /// Runs the compiled fragment shader reading `scratch.texture` (`t_src`) and writing into
    /// `destination` (the layer's composite target).
    pub(super) fn encode(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        scratch: &Scratch,
        destination: &wgpu::TextureView,
    ) {
        let Some(hash) = scratch.pipeline_hash else { return };
        let Some(CompileState::Working(pipeline)) =
            self.entries.iter().find(|e| e.hash == hash).map(|e| &e.state)
        else {
            return;
        };
        if scratch.size[0] <= 0.0 || scratch.size[1] <= 0.0 {
            return;
        }
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("element shader"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: destination,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                    store: wgpu::StoreOp::Store,
                },
            })],
            ..Default::default()
        });
        pass.set_viewport(0.0, 0.0, scratch.size[0], scratch.size[1], 0.0, 1.0);
        pass.set_pipeline(pipeline);
        pass.set_bind_group(0, &scratch.bind_group, &[]);
        pass.draw(0..3, 0..1);
    }

    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.entries.len()
    }

    #[cfg(test)]
    pub(super) fn is_broken(&self, hash: u64) -> bool {
        self.entries
            .iter()
            .any(|e| e.hash == hash && matches!(e.state, CompileState::Broken))
    }

    #[cfg(test)]
    pub(super) fn pipeline(&self, hash: u64) -> Option<&wgpu::RenderPipeline> {
        self.entries.iter().find_map(|e| match &e.state {
            CompileState::Working(p) if e.hash == hash => Some(p),
            _ => None,
        })
    }
}

/// Per-target input texture and uniform buffer for an active element shader pass.
pub(super) struct Scratch {
    texture: wgpu::Texture,
    pub(super) view: wgpu::TextureView,
    uniforms: wgpu::Buffer,
    bind_group: wgpu::BindGroup,
    pipeline_hash: Option<u64>,
    size: [f32; 2],
    last_key: Option<(u64, [u32; 4], bool)>,
}

impl Scratch {
    #[inline]
    pub(super) fn active(&self) -> bool {
        self.pipeline_hash.is_some()
    }

    #[inline]
    pub(super) fn bytes(&self) -> u64 {
        u64::from(self.texture.width())
            * u64::from(self.texture.height())
            * u64::from(self.texture.format().block_copy_size(None).unwrap())
    }

    pub(super) fn forget_uniforms(&mut self) {
        self.last_key = None;
    }

    pub(super) fn prepare(
        &mut self,
        staging: &rune_staging::Staging,
        draw: &ElementShaderDraw,
        pipeline_hash: u64,
        layer_rect: [f32; 4],
        srgb_blend: bool,
    ) {
        self.pipeline_hash = Some(pipeline_hash);
        self.size = [layer_rect[2], layer_rect[3]];
        let key = (draw.state_hash, layer_rect.map(f32::to_bits), srgb_blend);
        if self.last_key == Some(key) {
            return;
        }
        let block = draw.uniform_block(layer_rect, srgb_blend);
        staging.write_buffer(&self.uniforms, 0, bytemuck::bytes_of(&block));
        self.last_key = Some(key);
    }
}

fn build_base(device: &wgpu::Device) -> super::pipelines::cache::ElementShaderBase {
    let bind_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("element shader inputs"),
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
                    min_binding_size: NonZeroU64::new(size_of::<UniformBlock>() as u64),
                },
                count: None,
            },
        ],
    });
    let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("element shader"),
        bind_group_layouts: &[Some(&bind_layout)],
        immediate_size: 0,
    });
    let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
        label: Some("element shader sampler"),
        mag_filter: wgpu::FilterMode::Linear,
        min_filter: wgpu::FilterMode::Linear,
        address_mode_u: wgpu::AddressMode::ClampToEdge,
        address_mode_v: wgpu::AddressMode::ClampToEdge,
        address_mode_w: wgpu::AddressMode::ClampToEdge,
        ..Default::default()
    });
    super::pipelines::cache::ElementShaderBase { bind_layout, pipeline_layout, sampler }
}

fn build_pipeline(
    device: &wgpu::Device,
    pipeline_layout: &wgpu::PipelineLayout,
    format: wgpu::TextureFormat,
    spec: &ShaderSpec,
) -> wgpu::RenderPipeline {
    let mut full = String::with_capacity(ELEMENT_SHADER_PRELUDE_WGSL.len() + spec.source().len() + 2);
    full.push_str(ELEMENT_SHADER_PRELUDE_WGSL);
    full.push('\n');
    full.push_str(spec.source());
    let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("element shader"),
        source: wgpu::ShaderSource::Wgsl(full.into()),
    });
    let pipeline_cache = super::pipelines::cache::wgpu_pipeline_cache(device);
    let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("element shader"),
        layout: Some(pipeline_layout),
        vertex: wgpu::VertexState {
            module: &module,
            entry_point: Some("rune_vs_main"),
            compilation_options: Default::default(),
            buffers: &[],
        },
        primitive: Default::default(),
        depth_stencil: None,
        multisample: Default::default(),
        fragment: Some(wgpu::FragmentState {
            module: &module,
            entry_point: Some(spec.entry_point()),
            compilation_options: Default::default(),
            targets: &[Some(wgpu::ColorTargetState {
                format,
                blend: None,
                write_mask: wgpu::ColorWrites::ALL,
            })],
        }),
        multiview_mask: None,
        cache: pipeline_cache.as_ref(),
    });
    super::pipelines::cache::note_pipeline_compiled(device);
    pipeline
}

fn compile_pipeline(
    device: &wgpu::Device,
    pipeline_layout: &wgpu::PipelineLayout,
    format: wgpu::TextureFormat,
    spec: &ShaderSpec,
    #[cfg(target_arch = "wasm32")] wake: &super::shader_check::WakeSlot,
    #[cfg(target_arch = "wasm32")] device_cache: Option<super::pipelines::cache::WeakCache>,
) -> CompileState {
    #[cfg(target_arch = "wasm32")]
    if let Some(scopes) = crate::platform::web::health::Scopes::push(device) {
        let pipeline = build_pipeline(device, pipeline_layout, format, spec);
        let answer = super::shader_check::pop_scope_answer(scopes, wake);
        return CompileState::Checking { pipeline, answer, device_cache };
    }
    #[cfg(target_arch = "wasm32")]
    drop(device_cache);
    let (pipeline, errors) = rune_gpu::health::with_error_scopes(device, || {
        build_pipeline(device, pipeline_layout, format, spec)
    });
    if let Some(err) = errors.internal.or(errors.memory).or(errors.validation) {
        report_compile_error(&err.to_string());
        CompileState::Broken
    } else {
        CompileState::Working(pipeline)
    }
}

fn report_compile_error(why: &str) {
    #[cfg(target_arch = "wasm32")]
    web_sys::console::error_1(
        &format!("rune: element shader failed to compile ({why}); drawing element unshaded").into(),
    );
    #[cfg(not(target_arch = "wasm32"))]
    eprintln!("rune: element shader failed to compile ({why}); drawing element unshaded");
}
