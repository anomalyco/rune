//! WGSL prelude, uniform ABI, draw descriptor, and low-level pipeline construction for per-element
//! custom fragment shaders (`El::shader`).
use std::mem::{offset_of, size_of};
use std::num::NonZeroU64;

pub use rune_paint::{
    ELEMENT_SHADER_PRELUDE_WGSL, MAX_SHADER_TEXTURES, MAX_SHADER_UNIFORM_BYTES,
    MAX_SHADER_UNIFORM_FLOATS, ShaderPending, ShaderSpec, ShaderStatus,
};

/// Sentinel placed in `Instance::params[3]` on a `Kind::Layer` marker that carries a custom
/// element shader (distinct from `0.0` plain layers and `1.0` `El::cache` layers).
pub const LAYER_SHADER_PARAM: f32 = 2.0;

/// Maximum number of compiled element-shader pipelines retained in the per-device and
/// per-renderer LRU caches.
pub const MAX_SHADER_PIPELINES: usize = 64;

/// Uniform buffer ABI for one auxiliary texture slot, matching `RuneShaderTex` in
/// [`ELEMENT_SHADER_PRELUDE_WGSL`].
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ShaderTexUniform {
    pub atlas_uv: [f32; 4],
    pub place_rect: [f32; 4],
    pub size: [f32; 2],
    pub flags: u32,
    pub _pad: u32,
}

/// Uniform buffer ABI matching `RuneShaderUniforms` in [`ELEMENT_SHADER_PRELUDE_WGSL`].
#[repr(C)]
#[derive(Clone, Copy, Debug)]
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
    pub tex: [ShaderTexUniform; MAX_SHADER_TEXTURES],
}

const _: () = {
    assert!(size_of::<ShaderTexUniform>() == 48);
    assert!(offset_of!(ShaderTexUniform, atlas_uv) == 0);
    assert!(offset_of!(ShaderTexUniform, place_rect) == 16);
    assert!(offset_of!(ShaderTexUniform, size) == 32);
    assert!(offset_of!(ShaderTexUniform, flags) == 40);
    assert!(size_of::<UniformBlock>() == 496);
    assert!(offset_of!(UniformBlock, size) == 0);
    assert!(offset_of!(UniformBlock, pixel_size) == 8);
    assert!(offset_of!(UniformBlock, layer_offset) == 16);
    assert!(offset_of!(UniformBlock, layer_size) == 24);
    assert!(offset_of!(UniformBlock, scale) == 32);
    assert!(offset_of!(UniformBlock, time) == 36);
    assert!(offset_of!(UniformBlock, param_count) == 40);
    assert!(offset_of!(UniformBlock, srgb_blend) == 44);
    assert!(offset_of!(UniformBlock, params) == 48);
    assert!(offset_of!(UniformBlock, tex) == 304);
};
crate::pod::impl_pod_zeroable!(ShaderTexUniform {
    atlas_uv: [f32; 4], place_rect: [f32; 4], size: [f32; 2], flags: u32, _pad: u32,
});
crate::pod::impl_pod_zeroable!(UniformBlock {
    size: [f32; 2], pixel_size: [f32; 2], layer_offset: [f32; 2], layer_size: [f32; 2],
    scale: f32, time: f32, param_count: u32, srgb_blend: u32,
    params: [[f32; 4]; 16], tex: [ShaderTexUniform; MAX_SHADER_TEXTURES],
});

/// Resolved per-frame auxiliary `Pixels` texture slot on [`ElementShaderDraw`].
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ElementShaderTexture {
    /// Image atlas page index in `Renderer::images` (`None` when unbound or empty).
    pub page: Option<u32>,
    /// Atlas sub-rect in texels `[origin_x, origin_y, width, height]`.
    pub atlas_uv: [f32; 4],
    /// Placed rect in element-local device pixels `[offset_x, offset_y, width, height]`.
    pub place_rect: [f32; 4],
    /// Source image pixel dimensions `[width, height]`.
    pub size: [f32; 2],
    /// Sampling and color-space bitmask matching `KIND_IMAGE`.
    pub flags: u32,
    /// Content revision tag (`(pixels_id, generation_and_frame)`) hashed into `state_hash`.
    pub content_tag: (u64, u64),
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
    /// Resolved auxiliary `Pixels` texture slots (`t_tex0`..`t_tex3`).
    pub textures: [ElementShaderTexture; MAX_SHADER_TEXTURES],
    /// Bitwise hash of shader identity and all resolved uniform/texture inputs, packed into the
    /// `Kind::Layer` marker's `uv` field so `Damage::plan` detects uniform/time/texture updates.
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
        let textures = [ElementShaderTexture::default(); MAX_SHADER_TEXTURES];
        let state_hash = hash_draw_state(
            spec.content_hash(),
            logical_size,
            element_rect,
            scale,
            time,
            &params,
            param_count,
            pending,
            &textures,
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
            textures,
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
            &self.textures,
        );
        self
    }

    /// Attaches resolved auxiliary `Pixels` texture slots and refreshes `state_hash`.
    pub fn with_textures(mut self, textures: [ElementShaderTexture; MAX_SHADER_TEXTURES]) -> Self {
        self.textures = textures;
        self.state_hash = hash_draw_state(
            self.spec.content_hash(),
            self.logical_size,
            self.element_rect,
            self.scale,
            self.time,
            &self.params,
            self.param_count,
            self.pending,
            &self.textures,
        );
        self
    }

    /// Translates the element rect in device pixels (used by isolated subtree captures and
    /// origin-translated scaled paints) so `layer_offset` and `state_hash` stay aligned with
    /// translated layer instances.
    pub fn translate(&mut self, dx: f32, dy: f32) {
        let mut changed = false;
        if dx.is_finite() {
            let next = self.element_rect[0] + dx;
            if next.is_finite() {
                self.element_rect[0] = next;
                changed = true;
            }
        }
        if dy.is_finite() {
            let next = self.element_rect[1] + dy;
            if next.is_finite() {
                self.element_rect[1] = next;
                changed = true;
            }
        }
        if !changed {
            return;
        }
        self.state_hash = hash_draw_state(
            self.spec.content_hash(),
            self.logical_size,
            self.element_rect,
            self.scale,
            self.time,
            &self.params,
            self.param_count,
            self.pending,
            &self.textures,
        );
    }

    pub fn uniform_block(&self, layer_rect: [f32; 4], srgb_blend: bool) -> UniformBlock {
        self.uniform_block_with_bound(layer_rect, srgb_blend, (1u8 << MAX_SHADER_TEXTURES) - 1)
    }

    pub fn uniform_block_with_bound(&self, layer_rect: [f32; 4], srgb_blend: bool, bound_mask: u8) -> UniformBlock {
        let tex = std::array::from_fn(|i| {
            let slot = self.textures[i];
            if slot.page.is_some() && (bound_mask & (1u8 << i)) != 0 {
                sanitize_tex_slot(slot)
            } else {
                ShaderTexUniform::default()
            }
        });
        UniformBlock {
            size: [finite_or(self.logical_size[0], 0.0), finite_or(self.logical_size[1], 0.0)],
            pixel_size: [finite_min_one(self.element_rect[2]), finite_min_one(self.element_rect[3])],
            layer_offset: [
                finite_diff(layer_rect[0], self.element_rect[0]),
                finite_diff(layer_rect[1], self.element_rect[1]),
            ],
            layer_size: [finite_min_one(layer_rect[2]), finite_min_one(layer_rect[3])],
            scale: finite_or(self.scale, 1.0),
            time: finite_or(self.time, 0.0),
            param_count: self.param_count.min(MAX_SHADER_UNIFORM_FLOATS as u32),
            srgb_blend: u32::from(srgb_blend),
            params: self.params,
            tex,
        }
    }
}

#[inline]
fn finite_or(v: f32, fallback: f32) -> f32 {
    if v.is_finite() { v } else { fallback }
}

#[inline]
fn finite_min_one(v: f32) -> f32 {
    if v.is_finite() { v.max(1.0) } else { 1.0 }
}

#[inline]
fn finite_diff(a: f32, b: f32) -> f32 {
    finite_or(a - b, 0.0)
}

fn sanitize_tex_slot(slot: ElementShaderTexture) -> ShaderTexUniform {
    let valid = slot.atlas_uv.iter().all(|v| v.is_finite())
        && slot.place_rect.iter().all(|v| v.is_finite())
        && slot.size.iter().all(|v| v.is_finite() && *v >= 0.0)
        && slot.atlas_uv[2] > 0.0
        && slot.atlas_uv[3] > 0.0
        && slot.place_rect[2] > 0.0
        && slot.place_rect[3] > 0.0;
    if valid {
        ShaderTexUniform {
            atlas_uv: slot.atlas_uv,
            place_rect: slot.place_rect,
            size: slot.size,
            flags: slot.flags,
            _pad: 0,
        }
    } else {
        ShaderTexUniform::default()
    }
}

#[allow(clippy::too_many_arguments)]
fn hash_draw_state(
    spec_hash: u64,
    logical_size: [f32; 2],
    element_rect: [f32; 4],
    scale: f32,
    time: f32,
    params: &[[f32; 4]; 16],
    param_count: u32,
    pending: ShaderPending,
    textures: &[ElementShaderTexture; MAX_SHADER_TEXTURES],
) -> u64 {
    use std::hash::Hasher;
    let mut h = rune_motion::Fx::default();
    h.write_u64(spec_hash);
    for v in logical_size {
        h.write_u32(v.to_bits());
    }
    for v in element_rect {
        h.write_u32(v.to_bits());
    }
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
    for t in textures {
        h.write_u32(t.page.unwrap_or(u32::MAX));
        if t.page.is_some() {
            for v in t.atlas_uv {
                h.write_u32(v.to_bits());
            }
            for v in t.place_rect {
                h.write_u32(v.to_bits());
            }
            for v in t.size {
                h.write_u32(v.to_bits());
            }
            h.write_u32(t.flags);
            h.write_u64(t.content_tag.0);
            h.write_u64(t.content_tag.1);
        }
    }
    h.finish()
}

pub fn build_base(device: &rune_gpu::Device) -> super::super::pipelines::cache::ElementShaderBase {
    let tex_entry = |binding: u32| rune_gpu::BindGroupLayoutEntry {
        binding,
        visibility: rune_gpu::ShaderStages::FRAGMENT,
        ty: rune_gpu::BindingType::Texture {
            sample_type: rune_gpu::TextureSampleType::Float { filterable: true },
            view_dimension: rune_gpu::TextureViewDimension::D2,
            multisampled: false,
        },
        count: None,
    };
    let bind_layout = device.create_bind_group_layout(&rune_gpu::BindGroupLayoutDescriptor {
        label: Some("element shader inputs"),
        entries: &[
            tex_entry(0),
            rune_gpu::BindGroupLayoutEntry {
                binding: 1,
                visibility: rune_gpu::ShaderStages::FRAGMENT,
                ty: rune_gpu::BindingType::Sampler(rune_gpu::SamplerBindingType::Filtering),
                count: None,
            },
            rune_gpu::BindGroupLayoutEntry {
                binding: 2,
                visibility: rune_gpu::ShaderStages::VERTEX_FRAGMENT,
                ty: rune_gpu::BindingType::Buffer {
                    ty: rune_gpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: NonZeroU64::new(size_of::<UniformBlock>() as u64),
                },
                count: None,
            },
            tex_entry(3),
            tex_entry(4),
            tex_entry(5),
            tex_entry(6),
        ],
    });
    let pipeline_layout = device.create_pipeline_layout(&rune_gpu::PipelineLayoutDescriptor {
        label: Some("element shader"),
        bind_group_layouts: &[Some(&bind_layout)],
        immediate_size: 0,
    });
    let sampler = device.create_sampler(&rune_gpu::SamplerDescriptor {
        label: Some("element shader sampler"),
        mag_filter: rune_gpu::FilterMode::Linear,
        min_filter: rune_gpu::FilterMode::Linear,
        address_mode_u: rune_gpu::AddressMode::ClampToEdge,
        address_mode_v: rune_gpu::AddressMode::ClampToEdge,
        address_mode_w: rune_gpu::AddressMode::ClampToEdge,
        ..Default::default()
    });
    let empty_texture = device.create_texture(&rune_gpu::TextureDescriptor {
        label: Some("element shader empty texture"),
        size: rune_gpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: rune_gpu::TextureDimension::D2,
        format: rune_gpu::TextureFormat::Rgba8UnormSrgb,
        usage: rune_gpu::TextureUsages::TEXTURE_BINDING | rune_gpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    let empty_view = empty_texture.create_view(&Default::default());
    let _empty_texture = std::sync::Arc::new(rune_staging::OwnedTexture::from(empty_texture));
    super::super::pipelines::cache::ElementShaderBase { bind_layout, pipeline_layout, sampler, _empty_texture, empty_view }
}

pub fn build_pipeline(
    device: &rune_gpu::Device,
    pipeline_layout: &rune_gpu::PipelineLayout,
    format: rune_gpu::TextureFormat,
    spec: &ShaderSpec,
) -> rune_gpu::RenderPipeline {
    let mut full = String::with_capacity(ELEMENT_SHADER_PRELUDE_WGSL.len() + spec.source().len() + 2);
    full.push_str(ELEMENT_SHADER_PRELUDE_WGSL);
    full.push('\n');
    full.push_str(spec.source());
    let pipeline = {
        rune_gpu::register_wgsl_compiler();
        let module = device.create_shader_module(rune_gpu::ShaderModuleDescriptor {
            label: Some("element shader"),
            source: rune_gpu::ShaderSource::Wgsl(full.into()),
        });
        let pipeline_cache = super::super::pipelines::cache::borrow_pipeline_cache(device);
        crate::pipelines::cache::create_render_pipeline(
            device,
            &rune_gpu::RenderPipelineDescriptor {
                label: Some("element shader"),
                layout: Some(pipeline_layout),
                vertex: rune_gpu::VertexState {
                    module: &module,
                    entry_point: Some("rune_vs_main"),
                    compilation_options: Default::default(),
                    buffers: &[],
                },
                primitive: Default::default(),
                depth_stencil: None,
                multisample: Default::default(),
                fragment: Some(rune_gpu::FragmentState {
                    module: &module,
                    entry_point: Some(spec.entry_point()),
                    compilation_options: Default::default(),
                    targets: &[Some(rune_gpu::ColorTargetState {
                        format,
                        blend: None,
                        write_mask: rune_gpu::ColorWrites::ALL,
                    })],
                }),
                multiview_mask: None,
                cache: pipeline_cache.as_deref(),
            },
        )
    };
    super::super::pipelines::cache::note_pipeline_compiled(device);
    pipeline
}
