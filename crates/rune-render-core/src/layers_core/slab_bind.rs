//! Shared uber group-0 bind-group builder and projection uniform stride constants.
//!
//! Kept in `layers_core` so `fill`, `upload`, and `pipelines` never depend on the full
//! offscreen `layers::slab::LayerSlabs` allocator.

#![forbid(unsafe_code)]

use crate::{Globals, Instance, SPATIAL_TABLE_BYTES};

/// Byte size of one isolated layer's `vec4<f32>` projection uniform (`[x, y, w, h]`).
pub const PROJ_BYTES: u64 = 16;

/// Byte stride of one isolated layer's composite quad vertex (`Instance`, 128 bytes).
pub const QUAD_STRIDE: u64 = std::mem::size_of::<Instance>() as u64;

/// Computes the byte stride between consecutive projection uniform slots so every slot offset
/// satisfies both `min_uniform_buffer_offset_alignment` (guaranteed power-of-two by WebGPU) and
/// `wgpu::COPY_BUFFER_ALIGNMENT` (4 B), while holding at least [`PROJ_BYTES`] (16 B).
#[inline]
pub const fn align_projection_stride(min_uniform_align: u32) -> u64 {
    let raw = min_uniform_align as u64;
    let align = if raw < rune_gpu::COPY_BUFFER_ALIGNMENT {
        rune_gpu::COPY_BUFFER_ALIGNMENT
    } else {
        raw
    };
    let pow2 = if align.is_power_of_two() {
        align
    } else {
        align.next_power_of_two()
    };
    PROJ_BYTES.next_multiple_of(pow2)
}

/// Builds the uber group-0 bind group with binding 3 pointing to an optional `(buffer, offset)`
/// 16-byte projection slice (or `globals`'s trailing stand-in slot when `target` is `None`).
#[allow(clippy::too_many_arguments)]
pub fn bind_group(
    device: &rune_gpu::Device,
    layout: &rune_gpu::BindGroupLayout,
    globals: &rune_gpu::Buffer,
    spatial: &rune_gpu::Buffer,
    outlines: Option<&rune_gpu::Texture>,
    atlas: &rune_gpu::Texture,
    images: &rune_gpu::Texture,
    image_sampler: &rune_gpu::Sampler,
    target: Option<(&rune_gpu::Buffer, u64)>,
) -> rune_gpu::BindGroup {
    bind_group_inner(
        device,
        layout,
        globals,
        spatial,
        outlines,
        atlas,
        images,
        image_sampler,
        target,
        false,
        false,
        0,
    )
}

/// Like [`bind_group`], but binds `@binding(2)` (`images`) with the texture's full mip chain so
/// opt-in mipped layer composites can sample across levels with `textureSampleGrad`.
#[allow(clippy::too_many_arguments)]
#[doc(hidden)]
pub fn bind_group_all_mips(
    device: &rune_gpu::Device,
    layout: &rune_gpu::BindGroupLayout,
    globals: &rune_gpu::Buffer,
    spatial: &rune_gpu::Buffer,
    outlines: Option<&rune_gpu::Texture>,
    atlas: &rune_gpu::Texture,
    images: &rune_gpu::Texture,
    image_sampler: &rune_gpu::Sampler,
    target: Option<(&rune_gpu::Buffer, u64)>,
) -> rune_gpu::BindGroup {
    bind_group_inner(
        device,
        layout,
        globals,
        spatial,
        outlines,
        atlas,
        images,
        image_sampler,
        target,
        true,
        false,
        0,
    )
}
/// Like [`bind_group`], but binds `@binding(6)` (`images_plain`) through the image texture's plain
/// non-sRGB view for `mip` when supported by `device`. Callers must pass an aliasable image
/// texture created by `Renderer::image_texture` or `Renderer::block_image_texture`, never a layer target.
#[allow(dead_code)]
#[allow(clippy::too_many_arguments)]
#[doc(hidden)]
pub fn image_bind_group_mip(
    device: &rune_gpu::Device,
    layout: &rune_gpu::BindGroupLayout,
    globals: &rune_gpu::Buffer,
    spatial: &rune_gpu::Buffer,
    outlines: Option<&rune_gpu::Texture>,
    atlas: &rune_gpu::Texture,
    images: &rune_gpu::Texture,
    image_sampler: &rune_gpu::Sampler,
    target: Option<(&rune_gpu::Buffer, u64)>,
    mip: u32,
) -> rune_gpu::BindGroup {
    bind_group_inner(
        device,
        layout,
        globals,
        spatial,
        outlines,
        atlas,
        images,
        image_sampler,
        target,
        false,
        true,
        mip,
    )
}

#[allow(clippy::too_many_arguments)]
fn bind_group_inner(
    device: &rune_gpu::Device,
    layout: &rune_gpu::BindGroupLayout,
    globals: &rune_gpu::Buffer,
    spatial: &rune_gpu::Buffer,
    outlines: Option<&rune_gpu::Texture>,
    atlas: &rune_gpu::Texture,
    images: &rune_gpu::Texture,
    image_sampler: &rune_gpu::Sampler,
    target: Option<(&rune_gpu::Buffer, u64)>,
    all_mips: bool,
    alias_plain: bool,
    mip: u32,
) -> rune_gpu::BindGroup {
    let atlas_view = atlas.create_view(&Default::default());
    let image_view = crate::pipelines::descriptors::sampled_image_view(images, all_mips, mip);
    let image_plain =
        crate::pipelines::descriptors::plain_image_view_mip(device, images, alias_plain, mip);
    let outline_view = outlines.map(|t| t.create_view(&Default::default()));
    debug_assert!(spatial.size() >= SPATIAL_TABLE_BYTES as u64);
    let (buffer, offset) = target.unwrap_or_else(|| {
        debug_assert!(globals.size() >= std::mem::size_of::<Globals>() as u64 + PROJ_BYTES);
        (globals, globals.size() - PROJ_BYTES)
    });
    let entries = [
        rune_gpu::BindGroupEntry {
            binding: 0,
            resource: globals.as_entire_binding(),
        },
        rune_gpu::BindGroupEntry {
            binding: 1,
            resource: rune_gpu::BindingResource::TextureView(&atlas_view),
        },
        rune_gpu::BindGroupEntry {
            binding: 2,
            resource: rune_gpu::BindingResource::TextureView(&image_view),
        },
        rune_gpu::BindGroupEntry {
            binding: 3,
            resource: rune_gpu::BindingResource::Buffer(rune_gpu::BufferBinding {
                buffer,
                offset,
                size: std::num::NonZeroU64::new(PROJ_BYTES),
            }),
        },
        rune_gpu::BindGroupEntry {
            binding: 4,
            resource: rune_gpu::BindingResource::Sampler(image_sampler),
        },
        rune_gpu::BindGroupEntry {
            binding: 6,
            resource: rune_gpu::BindingResource::TextureView(&image_plain),
        },
        rune_gpu::BindGroupEntry {
            binding: 7,
            resource: rune_gpu::BindingResource::Buffer(rune_gpu::BufferBinding {
                buffer: spatial,
                offset: 0,
                size: std::num::NonZeroU64::new(SPATIAL_TABLE_BYTES as u64),
            }),
        },
        rune_gpu::BindGroupEntry {
            binding: 5,
            resource: rune_gpu::BindingResource::TextureView(
                outline_view.as_ref().unwrap_or(&atlas_view),
            ),
        },
    ];
    let count = if outline_view.is_some() { 8 } else { 7 };
    device.create_bind_group(&rune_gpu::BindGroupDescriptor {
        label: None,
        layout,
        entries: &entries[..count],
    })
}