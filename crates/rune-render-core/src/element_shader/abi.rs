//! WGSL prelude, uniform ABI, draw descriptor, and low-level pipeline construction for per-element
//! custom fragment shaders (`El::shader`).
use std::mem::{offset_of, size_of};
use std::num::NonZeroU64;

pub use rune_paint::{
    ELEMENT_SHADER_PRELUDE_WGSL, ElementShaderDraw, ElementShaderTexture, LAYER_SHADER_PARAM,
    MAX_SHADER_TEXTURES, MAX_SHADER_UNIFORM_BYTES, MAX_SHADER_UNIFORM_FLOATS, ShaderPending,
    ShaderSpec, ShaderStatus,
};

/// Maximum number of compiled element-shader pipelines retained in the per-device and
/// per-renderer LRU caches.
pub const MAX_SHADER_PIPELINES: usize = 64;

/// Whether eligible full-window standalone `El::shader` layers may draw straight into the main
/// frame pass instead of through two offscreen layer passes (phones and TVs, plus `test-hooks`).
pub const IN_PLACE_ENABLED: bool = cfg!(any(
    target_os = "android",
    target_os = "ios",
    target_os = "tvos",
    feature = "test-hooks",
));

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

impl UniformBlock {
    pub fn from_draw(draw: &ElementShaderDraw, layer_rect: [f32; 4], srgb_blend: bool) -> Self {
        Self::from_draw_with_bound(draw, layer_rect, srgb_blend, (1u8 << MAX_SHADER_TEXTURES) - 1)
    }

    pub fn from_draw_with_bound(
        draw: &ElementShaderDraw,
        layer_rect: [f32; 4],
        srgb_blend: bool,
        bound_mask: u8,
    ) -> Self {
        let tex = std::array::from_fn(|i| {
            let slot = draw.textures[i];
            if slot.page.is_some() && (bound_mask & (1u8 << i)) != 0 {
                sanitize_tex_slot(slot)
            } else {
                ShaderTexUniform::default()
            }
        });
        Self {
            size: [
                finite_or(draw.logical_size[0], 0.0),
                finite_or(draw.logical_size[1], 0.0),
            ],
            pixel_size: [
                finite_min_one(draw.element_rect[2]),
                finite_min_one(draw.element_rect[3]),
            ],
            layer_offset: [
                finite_diff(layer_rect[0], draw.element_rect[0]),
                finite_diff(layer_rect[1], draw.element_rect[1]),
            ],
            layer_size: [finite_min_one(layer_rect[2]), finite_min_one(layer_rect[3])],
            scale: finite_or(draw.scale, 1.0),
            time: finite_or(draw.time, 0.0),
            param_count: draw.param_count.min(MAX_SHADER_UNIFORM_FLOATS as u32),
            srgb_blend: u32::from(srgb_blend),
            params: draw.params,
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
        crate::register_wgsl_compiler();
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
                        // Over a cleared transparent layer target this preserves premultiplied
                        // output unchanged; drawn in place it matches the layer composite blend.
                        blend: IN_PLACE_ENABLED.then(|| crate::blend_state(crate::Blend::SourceOver)),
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
