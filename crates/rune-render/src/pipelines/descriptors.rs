//! The uber render pipeline descriptor, the sampled textures the CPU fills, and the bind group
//! the uber shader reads.

use super::{GPU_IMAGE_COPY_ON_GROW, cache};
use crate::{Globals, Renderer, dxbc, metallib};

impl Renderer {
    pub fn pipeline_with(
        device: &wgpu::Device,
        layout: &wgpu::PipelineLayout,
        shader: &dxbc::Shaders,
        format: wgpu::TextureFormat,
        vertex_entry: &str,
        label: &str,
        blend: wgpu::BlendState,
    ) -> wgpu::RenderPipeline {
        let pipeline_cache = cache::borrow_pipeline_cache(device);
        let pipeline = shader.create_render_pipeline(
            device,
            &dxbc::RenderPipelineSpec {
                label: Some(label),
                layout: Some(layout),
                vertex_entry: Some(vertex_entry),
                vertex_buffers: &[Some(metallib::uber_vertex_layout())],
                primitive: metallib::uber_primitive(),
                fragment_entry: Some("fs"),
                fragment_constants: &[],
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: Some(blend),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
                cache: pipeline_cache.as_deref(),
            },
        );
        cache::note_pipeline_compiled(device);
        pipeline
    }

    pub fn image_texture(device: &wgpu::Device, width: u32, height: u32) -> wgpu::Texture {
        let usage = if GPU_IMAGE_COPY_ON_GROW {
            wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::COPY_SRC
        } else {
            wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST
        };
        let format = wgpu::TextureFormat::Rgba8UnormSrgb;
        Self::texture_with_usage(
            device,
            "image atlas",
            format,
            width,
            height,
            usage,
            plain_view_formats(device, format),
        )
    }

    /// A sampled texture the CPU fills with `write_rows`.
    pub fn texture(device: &wgpu::Device, label: &str, format: wgpu::TextureFormat, width: u32, height: u32) -> wgpu::Texture {
        Self::texture_with_usage(
            device,
            label,
            format,
            width,
            height,
            wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            &[],
        )
    }

    fn texture_with_usage(
        device: &wgpu::Device,
        label: &str,
        format: wgpu::TextureFormat,
        width: u32,
        height: u32,
        usage: wgpu::TextureUsages,
        view_formats: &[wgpu::TextureFormat],
    ) -> wgpu::Texture {
        device.create_texture(&wgpu::TextureDescriptor {
            label: Some(label),
            size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage,
            view_formats,
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub fn bind_group(
        device: &wgpu::Device,
        layout: &wgpu::BindGroupLayout,
        globals: &wgpu::Buffer,
        outlines: Option<&wgpu::Texture>,
        atlas: &wgpu::Texture,
        images: &wgpu::Texture,
        image_sampler: &wgpu::Sampler,
        target: Option<&wgpu::Buffer>,
    ) -> wgpu::BindGroup {
        Self::bind_group_inner(device, layout, globals, outlines, atlas, images, image_sampler, target, false)
    }

    /// Like [`Self::bind_group`], but binds `@binding(6)` (`images_plain`) through the image
    /// atlas's plain `Rgba8Unorm` view when supported by `device`. Callers must pass a texture
    /// created by [`Self::image_texture`] (with `plain_view_formats`), never a layer target.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn image_bind_group(
        device: &wgpu::Device,
        layout: &wgpu::BindGroupLayout,
        globals: &wgpu::Buffer,
        outlines: Option<&wgpu::Texture>,
        atlas: &wgpu::Texture,
        images: &wgpu::Texture,
        image_sampler: &wgpu::Sampler,
        target: Option<&wgpu::Buffer>,
    ) -> wgpu::BindGroup {
        Self::bind_group_inner(device, layout, globals, outlines, atlas, images, image_sampler, target, true)
    }

    #[allow(clippy::too_many_arguments)]
    fn bind_group_inner(
        device: &wgpu::Device,
        layout: &wgpu::BindGroupLayout,
        globals: &wgpu::Buffer,
        outlines: Option<&wgpu::Texture>,
        atlas: &wgpu::Texture,
        images: &wgpu::Texture,
        image_sampler: &wgpu::Sampler,
        target: Option<&wgpu::Buffer>,
        alias_plain: bool,
    ) -> wgpu::BindGroup {
        let atlas_view = atlas.create_view(&Default::default());
        let image_view = images.create_view(&Default::default());
        let image_plain = plain_image_view(device, images, alias_plain);
        let outline_view = outlines.map(|t| t.create_view(&Default::default()));
        // `globals` is sized to `globals_target_offset + 16` in `try_create_warm`, so its
        // trailing 16-byte stand-in slot sits at `globals.size() - 16` without calling `device.limits()`.
        debug_assert!(globals.size() >= std::mem::size_of::<Globals>() as u64 + 16);
        let fallback_offset = globals.size() - 16;
        let entries = [
            wgpu::BindGroupEntry { binding: 0, resource: globals.as_entire_binding() },
            wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&atlas_view) },
            wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(&image_view) },
            wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                buffer: target.unwrap_or(globals),
                offset: if target.is_some() { 0 } else { fallback_offset },
                size: std::num::NonZeroU64::new(16),
            }) },
            wgpu::BindGroupEntry { binding: 4, resource: wgpu::BindingResource::Sampler(image_sampler) },
            wgpu::BindGroupEntry { binding: 6, resource: wgpu::BindingResource::TextureView(&image_plain) },
            // The Windfoil shader's outline store (render/variant.rs); Classic has no binding 5.
            wgpu::BindGroupEntry {
                binding: 5,
                resource: wgpu::BindingResource::TextureView(outline_view.as_ref().unwrap_or(&atlas_view)),
            },
        ];
        let count = if outline_view.is_some() { 7 } else { 6 };
        device.create_bind_group(&wgpu::BindGroupDescriptor { label: None, layout, entries: &entries[..count] })
    }
}

/// Whether `device` supports aliasing an `Rgba8UnormSrgb` image-atlas texture with a plain
/// `Rgba8Unorm` view. `wgpu::Backend::Gl` (WebGL2 and Android/Linux GLES) lacks
/// `DownlevelFlags::VIEW_FORMATS` and ignores view-format reinterpretation.
#[inline]
pub(crate) fn supports_plain_image_view(device: &wgpu::Device) -> bool {
    device.adapter_info().backend != wgpu::Backend::Gl
}

/// Extra view formats for a sampled image-atlas texture: `Rgba8Unorm` beside `Rgba8UnormSrgb`
/// when the backend supports view-format aliasing so `images_plain` reads encoded sRGB bytes
/// without hardware sRGB decode + `srgb_encode`.
#[inline]
pub(crate) fn plain_view_formats(
    device: &wgpu::Device,
    format: wgpu::TextureFormat,
) -> &'static [wgpu::TextureFormat] {
    if format == wgpu::TextureFormat::Rgba8UnormSrgb && supports_plain_image_view(device) {
        &[wgpu::TextureFormat::Rgba8Unorm]
    } else {
        &[]
    }
}

/// Creates the `@binding(6)` (`images_plain`) texture view: an `Rgba8Unorm` alias for an
/// aliasable image-atlas texture (`alias_plain == true`), or the texture's default view otherwise
/// (isolated layer targets created with `view_formats: &[]`, glyph pages, or GLES/WebGL2).
#[inline]
pub(crate) fn plain_image_view(
    device: &wgpu::Device,
    images: &wgpu::Texture,
    alias_plain: bool,
) -> wgpu::TextureView {
    let format = if alias_plain {
        plain_view_formats(device, images.format()).first().copied()
    } else {
        None
    };
    images.create_view(&wgpu::TextureViewDescriptor {
        format,
        ..Default::default()
    })
}
