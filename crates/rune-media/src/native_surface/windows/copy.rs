//! D3D12 copy-ring allocation and single-plane / biplanar (`NV12` / `P010`) copy encoding from
//! opened shared `ID3D12Resource`s into Rune-owned `wgpu::Texture` slots.

#![allow(unsafe_code)]

use super::{COPY_SLOTS, format};
use crate::native_surface::{Format, pipeline};
use ::windows::Win32::Graphics::Direct3D12::ID3D12Resource;
use std::sync::{Arc, Weak};
use wgpu::hal::api::Dx12;

pub(super) struct CopySlot {
    pub(super) textures: [wgpu::Texture; 2],
    /// Weak handle to the `Imported` frame currently using this slot; `strong_count() == 0`
    /// means no live cache entry, prepared draw, or in-flight submission still uses it.
    pub(super) in_use: Weak<()>,
}

pub(super) struct CopyRing {
    pub(super) surface: usize,
    pub(super) size: [u32; 2],
    pub(super) formats: [wgpu::TextureFormat; 2],
    pub(super) slots: Vec<CopySlot>,
}

pub(super) fn acquire_copy_slot(
    device: &wgpu::Device,
    copies: &mut Vec<CopyRing>,
    needs_poll: &mut bool,
    surface: usize,
    size: [u32; 2],
    fmt: Format,
) -> ([wgpu::Texture; 2], Option<Arc<()>>) {
    let (formats, biplanar) = format::copy_plane_formats(fmt);
    let i = match copies.iter().position(|r| r.surface == surface) {
        Some(i) => i,
        None => {
            copies.push(CopyRing { surface, size, formats, slots: Vec::new() });
            copies.len() - 1
        }
    };
    let ring = &mut copies[i];
    if ring.size != size || ring.formats != formats {
        ring.size = size;
        ring.formats = formats;
        ring.slots.clear();
        *needs_poll = true;
    }
    // Prefer an idle slot and rotate it to the back so slots cycle evenly.
    if let Some(i) = ring.slots.iter().position(|s| s.in_use.strong_count() == 0) {
        ring.slots[i..].rotate_left(1);
        let slot = ring.slots.last_mut().expect("position guarantees non-empty");
        let lease = Arc::new(());
        slot.in_use = Arc::downgrade(&lease);
        return (slot.textures.clone(), Some(lease));
    }
    let mut d0 = pipeline::descriptor(size[0], size[1], formats[0]);
    d0.usage |= wgpu::TextureUsages::COPY_DST;
    let t0 = device.create_texture(&d0);
    let textures = if biplanar {
        let mut d1 = pipeline::descriptor(size[0] / 2, size[1] / 2, formats[1]);
        d1.usage |= wgpu::TextureUsages::COPY_DST;
        [t0, device.create_texture(&d1)]
    } else {
        [t0.clone(), t0]
    };
    if ring.slots.len() < COPY_SLOTS {
        let lease = Arc::new(());
        ring.slots.push(CopySlot { textures: textures.clone(), in_use: Arc::downgrade(&lease) });
        (textures, Some(lease))
    } else {
        // All pooled slots are held by live/in-flight frames: allocate a one-shot texture
        // so we never overwrite a target an unsubmitted or in-flight draw still samples.
        (textures, None)
    }
}

/// Encodes copy command(s) from `resource` (`array_slice` of `array_size`) into `owned` on
/// `encoder`, supporting single-plane (`BGRA8`/`RGBA16F`) and biplanar (`NV12`/`P010`) textures.
#[allow(clippy::too_many_arguments)]
pub(super) fn encode_resource_copy(
    device: &wgpu::Device,
    encoder: &mut wgpu::CommandEncoder,
    resource: ID3D12Resource,
    size: [u32; 2],
    fmt: Format,
    array_size: u32,
    array_slice: u32,
    owned: &[wgpu::Texture; 2],
) {
    let [width, height] = size;
    let (plane_formats, biplanar) = format::copy_plane_formats(fmt);
    let copy_extent = |w, h| wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 };
    if !biplanar {
        let mut desc = pipeline::descriptor(width, height, plane_formats[0]);
        desc.size.depth_or_array_layers = array_size;
        desc.usage = wgpu::TextureUsages::COPY_SRC;
        // SAFETY: `resource` was opened on `device` and validated against `desc`.
        let hal = unsafe {
            wgpu::hal::dx12::Device::texture_from_raw(
                resource,
                desc.format,
                desc.dimension,
                desc.size,
                desc.mip_level_count,
                desc.sample_count,
            )
        };
        if array_size == 1 {
            // Single-slice shared resource enters and leaves in COMMON (`PRESENT`).
            // SAFETY: `hal` matches `desc` and belongs to `device`.
            let source = unsafe {
                device.create_texture_from_hal::<Dx12>(hal, &desc, wgpu::TextureUses::PRESENT)
            };
            encoder.copy_texture_to_texture(
                source.as_image_copy(),
                owned[0].as_image_copy(),
                copy_extent(width, height),
            );
            encoder.transition_resources(
                std::iter::empty(),
                std::iter::once(wgpu::TextureTransition {
                    texture: &source,
                    selector: None,
                    state: wgpu::TextureUses::PRESENT,
                }),
            );
        } else {
            // Multi-slice shared array: rely on D3D12 implicit COMMON -> COPY_SOURCE promotion
            // and post-submission decay back to COMMON.
            // SAFETY: `hal` matches `desc` and belongs to `device`; read-only copy.
            let source = unsafe {
                device.create_texture_from_hal::<Dx12>(hal, &desc, wgpu::TextureUses::COPY_SRC)
            };
            encoder.copy_texture_to_texture(
                wgpu::TexelCopyTextureInfo {
                    texture: &source,
                    mip_level: 0,
                    origin: wgpu::Origin3d { x: 0, y: 0, z: array_slice },
                    aspect: wgpu::TextureAspect::All,
                },
                owned[0].as_image_copy(),
                copy_extent(width, height),
            );
        }
        return;
    }
    let (cw, ch) = (width / 2, height / 2);
    let wrap_plane = |res: ID3D12Resource, w: u32, h: u32, tex_fmt, plane_idx: u32| {
        let mut desc = pipeline::descriptor(w, h, tex_fmt);
        desc.size.depth_or_array_layers = array_size;
        desc.usage = wgpu::TextureUsages::COPY_SRC;
        // SAFETY: `res` is a validated 2D single-mip NV12/P010 texture of `width`x`height` with
        // `array_size` slices on `device`; `plane_idx` selects luma (0) or chroma (1).
        let hal = unsafe {
            wgpu::hal::dx12::Device::texture_from_raw(
                res,
                desc.format,
                desc.dimension,
                desc.size,
                desc.mip_level_count,
                desc.sample_count,
            )
        }
        .with_plane_slice(plane_idx);
        // Register as `COPY_SRC` so wgpu emits no redundant aliased transition barriers: D3D12
        // implicitly promotes shared resources from COMMON to COPY_SOURCE on read and decays them
        // back to COMMON after `ExecuteCommandLists`.
        // SAFETY: `hal` matches `desc` and is only read via `CopyTextureRegion`.
        unsafe { device.create_texture_from_hal::<Dx12>(hal, &desc, wgpu::TextureUses::COPY_SRC) }
    };
    let src_y = wrap_plane(resource.clone(), width, height, plane_formats[0], 0);
    let src_uv = wrap_plane(resource, cw, ch, plane_formats[1], 1);
    encoder.copy_texture_to_texture(
        wgpu::TexelCopyTextureInfo {
            texture: &src_y,
            mip_level: 0,
            origin: wgpu::Origin3d { x: 0, y: 0, z: array_slice },
            aspect: wgpu::TextureAspect::All,
        },
        owned[0].as_image_copy(),
        copy_extent(width, height),
    );
    encoder.copy_texture_to_texture(
        wgpu::TexelCopyTextureInfo {
            texture: &src_uv,
            mip_level: 0,
            origin: wgpu::Origin3d { x: 0, y: 0, z: array_slice },
            aspect: wgpu::TextureAspect::All,
        },
        owned[1].as_image_copy(),
        copy_extent(cw, ch),
    );
}