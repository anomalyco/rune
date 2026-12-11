//! WGSL prelude, uniform ABI, draw descriptor, and low-level pipeline construction for per-element
//! custom fragment shaders (`El::shader`).
use std::mem::{offset_of, size_of};
use std::num::NonZeroU64;

use bytemuck::{Pod, Zeroable};

/// Maximum number of `f32` uniform scalars a custom element shader can receive (16 `vec4<f32>`
/// slots = 256 bytes).
pub const MAX_SHADER_UNIFORM_FLOATS: usize = 64;

/// Maximum size in bytes of caller uniform data passed to a custom element shader (256 bytes).
pub const MAX_SHADER_UNIFORM_BYTES: usize = MAX_SHADER_UNIFORM_FLOATS * 4;

/// Content-addressed WGSL fragment shader specification for `ElementShader`.
///
/// Construct once (for example from `include_str!("effect.wgsl")`) and clone cheaply across
/// frames. The GPU pipeline cache keys on [`Self::content_hash`], so distinct clones or freshly
/// constructed specs with identical WGSL source and entry point share the same compiled pipeline.
#[derive(Clone, Debug)]
pub struct ShaderSpec {
    source: std::sync::Arc<str>,
    entry_point: std::sync::Arc<str>,
    hash: u64,
}

impl ShaderSpec {
    /// Creates a shader specification from WGSL fragment source using the default `"fs_main"`
    /// entry point.
    pub fn new(source: impl Into<std::sync::Arc<str>>) -> Self {
        Self::with_entry_point(source, "fs_main")
    }

    /// Creates a shader specification from WGSL fragment source and a custom fragment entry point
    /// name.
    pub fn with_entry_point(
        source: impl Into<std::sync::Arc<str>>,
        entry_point: impl Into<std::sync::Arc<str>>,
    ) -> Self {
        let source: std::sync::Arc<str> = source.into();
        let entry_point: std::sync::Arc<str> = entry_point.into();
        let hash = hash_shader_spec(&source, &entry_point);
        Self { source, entry_point, hash }
    }

    /// WGSL fragment shader source supplied by the caller (appended after Rune's prelude).
    #[inline]
    pub fn source(&self) -> &str {
        &self.source
    }

    /// Fragment entry point function name (defaults to `"fs_main"`).
    #[inline]
    pub fn entry_point(&self) -> &str {
        &self.entry_point
    }

    /// Content hash derived from the shader source and entry point name.
    #[inline]
    pub fn content_hash(&self) -> u64 {
        self.hash
    }
}

impl PartialEq for ShaderSpec {
    fn eq(&self, other: &Self) -> bool {
        self.hash == other.hash
            && (std::sync::Arc::ptr_eq(&self.entry_point, &other.entry_point)
                || self.entry_point == other.entry_point)
            && (std::sync::Arc::ptr_eq(&self.source, &other.source) || self.source == other.source)
    }
}

impl Eq for ShaderSpec {}

impl std::hash::Hash for ShaderSpec {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.hash.hash(state);
    }
}

impl From<&str> for ShaderSpec {
    fn from(source: &str) -> Self {
        Self::new(source)
    }
}

impl From<String> for ShaderSpec {
    fn from(source: String) -> Self {
        Self::new(source)
    }
}

impl From<std::sync::Arc<str>> for ShaderSpec {
    fn from(source: std::sync::Arc<str>) -> Self {
        Self::new(source)
    }
}

impl From<&ShaderSpec> for ShaderSpec {
    fn from(spec: &ShaderSpec) -> Self {
        spec.clone()
    }
}

fn hash_shader_spec(source: &str, entry_point: &str) -> u64 {
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"rune-element-shader-v1\0");
    hasher.update(entry_point.as_bytes());
    hasher.update(b"\0");
    hasher.update(source.as_bytes());
    let digest = hasher.finalize();
    // `as_bytes()` is `&[u8; 32]`, so this pattern is irrefutable: no slice length check or panic path.
    let &[b0, b1, b2, b3, b4, b5, b6, b7, ..] = digest.as_bytes();
    u64::from_le_bytes([b0, b1, b2, b3, b4, b5, b6, b7])
}

/// Sentinel placed in `Instance::params[3]` on a `Kind::Layer` marker that carries a custom
/// element shader (distinct from `0.0` plain layers and `1.0` `El::cache` layers).
pub const LAYER_SHADER_PARAM: f32 = 2.0;

/// Maximum number of compiled element-shader pipelines retained in the per-device and
/// per-renderer LRU caches.
pub const MAX_SHADER_PIPELINES: usize = 64;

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
pub struct UniformBlock {
    pub size: [f32; 2],
    pub pixel_size: [f32; 2],
    pub layer_offset: [f32; 2],
    pub layer_size: [f32; 2],
    pub scale: f32,
    pub time: f32,
    pub param_count: u32,
    pub srgb_blend: u32,
    pub params: [[f32; 4]; 16],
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

/// What Rune draws for an `El::shader` layer while its GPU pipeline is compiling
/// asynchronously (on a native background worker thread or a WebGPU async error scope).
///
/// Defaults to [`Self::Unshaded`], which draws the element and its subtree without the shader
/// until compilation settles. Reveal-style shaders that mount the element masked or cut away can
/// opt into [`Self::Hidden`] so the unmasked element never flashes on screen during first compile.
#[repr(u8)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ShaderPending {
    /// Draw the element and its subtree unshaded while its shader pipeline compiles (default).
    #[default]
    Unshaded = 0,
    /// Skip drawing the layer and its subtree while its shader pipeline compiles. Once
    /// compilation settles, the worker wakes the window so the shaded element renders on the next
    /// frame. If compilation fails, the layer still falls back to drawing unshaded.
    Hidden = 1,
}

/// Resolved per-frame draw descriptor emitted by `RuntimeCore` for one `El::shader` layer.
#[derive(Clone, Debug)]
pub struct ElementShaderDraw {
    /// Index of the owning `Kind::Layer` instance in `RuntimeCore::instances`.
    pub layer_instance: u32,
    /// Content-addressed WGSL fragment shader specification.
    pub spec: ShaderSpec,
    /// Logical element size in points `[width, height]`.
    pub logical_size: [f32; 2],
    /// Element's own rect in window device pixels `[x, y, width, height]`.
    pub element_rect: [f32; 4],
    /// Effective device scale factor (device pixels per logical point).
    pub scale: f32,
    /// Elapsed runtime seconds when opt-in clock is enabled; `0.0` otherwise.
    pub time: f32,
    /// Resolved caller uniform scalars packed into 16 x `vec4<f32>`.
    pub params: [[f32; 4]; 16],
    /// Active `f32` scalar count (`0..=64`).
    pub param_count: u32,
    /// Pending-compile behavior while the pipeline compiles asynchronously.
    pub pending: ShaderPending,
    /// Bitwise hash of shader identity and all resolved uniform inputs, packed into the
    /// `Kind::Layer` marker's `uv` field so `Damage::plan` detects uniform/time updates.
    pub state_hash: u64,
}

impl ElementShaderDraw {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        layer_instance: u32,
        spec: ShaderSpec,
        logical_size: [f32; 2],
        element_rect: [f32; 4],
        scale: f32,
        time: f32,
        params: [[f32; 4]; 16],
        param_count: u32,
    ) -> Self {
        let pending = ShaderPending::Unshaded;
        let state_hash = hash_draw_state(
            spec.content_hash(),
            logical_size,
            element_rect,
            scale,
            time,
            &params,
            param_count,
            pending,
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
            pending,
            state_hash,
        }
    }

    /// Sets how this layer behaves while its shader pipeline is compiling asynchronously,
    /// updating `state_hash` so damage and frame-equality checks observe changes.
    pub fn with_pending(mut self, pending: ShaderPending) -> Self {
        self.pending = pending;
        self.state_hash = hash_draw_state(
            self.spec.content_hash(),
            self.logical_size,
            self.element_rect,
            self.scale,
            self.time,
            &self.params,
            self.param_count,
            self.pending,
        );
        self
    }

    /// Translates the element rect in device pixels (used by isolated subtree captures and
    /// origin-translated scaled paints) so `layer_offset` and `state_hash` stay aligned with
    /// translated layer instances.
    pub fn translate(&mut self, dx: f32, dy: f32) {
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
            self.pending,
        );
    }

    pub fn uniform_block(&self, layer_rect: [f32; 4], srgb_blend: bool) -> UniformBlock {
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
    pending: ShaderPending,
) -> u64 {
    use std::hash::Hasher;
    let mut h = rune_motion::Fx::default();
    h.write_u64(spec_hash);
    for v in logical_size { h.write_u32(v.to_bits()); }
    for v in element_rect { h.write_u32(v.to_bits()); }
    h.write_u32(scale.to_bits());
    h.write_u32(time.to_bits());
    h.write_u32(param_count);
    h.write_u8(pending as u8);
    let active_vecs = (param_count as usize).div_ceil(4).min(16);
    for v in &params[..active_vecs] {
        for lane in v {
            h.write_u32(lane.to_bits());
        }
    }
    h.finish()
}

pub fn build_base(device: &wgpu::Device) -> super::super::pipelines::cache::ElementShaderBase {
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
    super::super::pipelines::cache::ElementShaderBase { bind_layout, pipeline_layout, sampler }
}

pub fn build_pipeline(
    device: &wgpu::Device,
    pipeline_layout: &wgpu::PipelineLayout,
    format: wgpu::TextureFormat,
    spec: &ShaderSpec,
) -> wgpu::RenderPipeline {
    let mut full = String::with_capacity(ELEMENT_SHADER_PRELUDE_WGSL.len() + spec.source().len() + 2);
    full.push_str(ELEMENT_SHADER_PRELUDE_WGSL);
    full.push('\n');
    full.push_str(spec.source());
    let pipeline = crate::dxbc::release_vulkan_ir_after(|| {
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("element shader"),
            source: wgpu::ShaderSource::Wgsl(full.into()),
        });
        let pipeline_cache = super::super::pipelines::cache::borrow_pipeline_cache(device);
        device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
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
            cache: pipeline_cache.as_deref(),
        })
    });
    super::super::pipelines::cache::note_pipeline_compiled(device);
    pipeline
}
