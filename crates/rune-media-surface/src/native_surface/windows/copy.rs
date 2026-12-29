//! D3D12 copy-ring allocation, cached HAL source wrappers, and single-plane / biplanar (`NV12` /
//! `P010`) copy encoding from opened shared `ID3D12Resource`s into Rune-owned `rune_gpu::Texture` slots.

#![allow(unsafe_code)]

use super::{COPY_SLOTS, format};
use crate::native_surface::{Format, pipeline};
use rune_gpu::win_com::ID3D12Resource;
use std::sync::{Arc, Weak};

/// Cached `rune_gpu::Texture` HAL wrapper(s) over an opened shared `ID3D12Resource`, created once per
/// handle open and reused across frames instead of creating and dropping ephemeral `rune_gpu::Texture`
/// wrappers on every shared-texture copy.
#[derive(Clone)]
pub(super) enum CachedSourceTextures {
    Single(rune_gpu::Texture),
    Biplanar([rune_gpu::Texture; 2]),
    /// Direct-sampled shader-resource wrapper(s) kept in
    /// `NON_PIXEL_SHADER_RESOURCE | PIXEL_SHADER_RESOURCE`. Single-plane formats repeat the same
    /// handle in both slots; biplanar formats hold `[luma, chroma]`.
    Direct([rune_gpu::Texture; 2]),
}

pub(super) struct CopySlot {
    pub(super) textures: [rune_gpu::Texture; 2],
    /// Weak handle to the `Imported` frame currently using this slot; `strong_count() == 0`
    /// means no live cache entry, prepared draw, or in-flight submission still uses it.
    pub(super) in_use: Weak<()>,
}

pub(super) struct CopyRing {
    pub(super) surface: usize,
    pub(super) size: [u32; 2],
    pub(super) formats: [rune_gpu::TextureFormat; 2],
    pub(super) slots: Vec<CopySlot>,
    pub(super) last_import_frame_gen: u64,
}

pub(super) fn acquire_copy_slot(
    device: &rune_gpu::Device,
    copies: &mut Vec<CopyRing>,
    needs_poll: &mut bool,
    surface: usize,
    size: [u32; 2],
    fmt: Format,
    frame_gen: u64,
) -> ([rune_gpu::Texture; 2], Option<Arc<()>>) {
    let (formats, biplanar) = format::copy_plane_formats(fmt);
    let i = match copies.iter().position(|r| r.surface == surface) {
        Some(i) => i,
        None => {
            copies.push(CopyRing {
                surface,
                size,
                formats,
                slots: Vec::new(),
                last_import_frame_gen: frame_gen,
            });
            copies.len() - 1
        }
    };
    let ring = &mut copies[i];
    ring.last_import_frame_gen = frame_gen;
    if ring.size != size || ring.formats != formats {
        ring.size = size;
        ring.formats = formats;
        ring.slots.clear();
        *needs_poll = true;
    }
    // Prefer an idle slot and rotate it to the back so slots cycle evenly.
    if let Some(i) = ring.slots.iter().position(|s| s.in_use.strong_count() == 0) {
        ring.slots[i..].rotate_left(1);
        let slot = ring
            .slots
            .last_mut()
            .expect("position guarantees non-empty");
        let lease = Arc::new(());
        slot.in_use = Arc::downgrade(&lease);
        return (slot.textures.clone(), Some(lease));
    }
    let mut d0 = pipeline::descriptor(size[0], size[1], formats[0]);
    d0.usage |= rune_gpu::TextureUsages::COPY_DST;
    let t0 = device.create_texture(&d0);
    let textures = if biplanar {
        let mut d1 = pipeline::descriptor(size[0] / 2, size[1] / 2, formats[1]);
        d1.usage |= rune_gpu::TextureUsages::COPY_DST;
        [t0, device.create_texture(&d1)]
    } else {
        [t0.clone(), t0]
    };
    if ring.slots.len() < COPY_SLOTS {
        let lease = Arc::new(());
        ring.slots.push(CopySlot {
            textures: textures.clone(),
            in_use: Arc::downgrade(&lease),
        });
        (textures, Some(lease))
    } else {
        // All pooled slots are held by live/in-flight frames: allocate a one-shot texture
        // so we never overwrite a target an unsubmitted or in-flight draw still samples.
        (textures, None)
    }
}

/// Shrinks idle (`current_frame_gen > ring.last_import_frame_gen`) or unshown (`!is_shown`)
/// surfaces' `CopyRing`s from `COPY_SLOTS` down to 1 resident slot while preserving any actively
/// leased (`in_use.strong_count() > 0`) slots. Returns `true` when at least one slot was released.
pub(super) fn trim_idle_copy_rings(
    copies: &mut [CopyRing],
    current_frame_gen: u64,
    is_shown: impl Fn(usize) -> bool,
    evicted_out: &mut Vec<rune_gpu::Texture>,
) -> bool {
    let mut dropped = false;
    for ring in copies {
        if is_shown(ring.surface) && ring.last_import_frame_gen >= current_frame_gen {
            continue;
        }
        if ring.slots.len() <= 1 {
            continue;
        }
        let leased_count = ring
            .slots
            .iter()
            .filter(|s| s.in_use.strong_count() > 0)
            .count();
        let mut idle_to_keep = if leased_count == 0 { 1usize } else { 0usize };
        let before = ring.slots.len();
        ring.slots.retain(|slot| {
            if slot.in_use.strong_count() > 0 {
                true
            } else if idle_to_keep > 0 {
                idle_to_keep -= 1;
                true
            } else {
                evicted_out.push(slot.textures[0].clone());
                false
            }
        });
        if ring.slots.len() < before {
            ring.slots.shrink_to_fit();
            dropped = true;
        }
    }
    dropped
}

/// Wraps an opened and validated shared `ID3D12Resource` in reusable `rune_gpu::Texture` handle(s).
pub(super) fn wrap_shared_resource(
    device: &rune_gpu::Device,
    resource: &ID3D12Resource,
    size: [u32; 2],
    fmt: Format,
    array_size: u32,
) -> CachedSourceTextures {
    let [width, height] = size;
    let (plane_formats, biplanar) = format::copy_plane_formats(fmt);
    if !biplanar {
        let mut desc = pipeline::descriptor(width, height, plane_formats[0]);
        desc.size.depth_or_array_layers = array_size;
        desc.usage = rune_gpu::TextureUsages::COPY_SRC;
        let initial_state = if array_size == 1 {
            rune_gpu::win_com::D3D12_RESOURCE_STATE_COMMON
        } else {
            rune_gpu::win_com::D3D12_RESOURCE_STATE_COPY_SOURCE
        };
        let source = device.texture_from_d3d12(resource.clone(), &desc, initial_state);
        return CachedSourceTextures::Single(source);
    }
    let (cw, ch) = (width / 2, height / 2);
    let wrap_plane = |res: ID3D12Resource, w: u32, h: u32, tex_fmt, plane_idx: u32| {
        let mut desc = pipeline::descriptor(w, h, tex_fmt);
        desc.size.depth_or_array_layers = array_size;
        desc.usage = rune_gpu::TextureUsages::COPY_SRC;
        device.texture_from_d3d12_plane(
            res,
            &desc,
            rune_gpu::win_com::D3D12_RESOURCE_STATE_COPY_SOURCE,
            plane_idx,
        )
    };
    let src_y = wrap_plane(resource.clone(), width, height, plane_formats[0], 0);
    let src_uv = wrap_plane(resource.clone(), cw, ch, plane_formats[1], 1);
    CachedSourceTextures::Biplanar([src_y, src_uv])
}

/// Wraps an opened, validated, single-slice shared `ID3D12Resource` for direct shader sampling
/// without a pooled copy.
///
/// The wrapper starts and stays in `NON_PIXEL_SHADER_RESOURCE | PIXEL_SHADER_RESOURCE` (matching
/// DX12 bind-group tracking and [`super::Importer::import_decoded`]): a shared resource in
/// `D3D12_RESOURCE_STATE_COMMON` is implicitly promoted to a read-only shader-resource state on
/// `ExecuteCommandLists` and implicitly decays back to `COMMON` afterward, so Rune emits no
/// explicit transition barrier on it.
pub(super) fn wrap_direct_resource(
    device: &rune_gpu::Device,
    resource: &ID3D12Resource,
    size: [u32; 2],
    fmt: Format,
) -> CachedSourceTextures {
    let [width, height] = size;
    let (plane_formats, biplanar) = format::copy_plane_formats(fmt);
    let initial_state = rune_gpu::win_com::D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE
        | rune_gpu::win_com::D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE;
    if !biplanar {
        let desc = pipeline::descriptor(width, height, plane_formats[0]);
        let tex = device.texture_from_d3d12(resource.clone(), &desc, initial_state);
        return CachedSourceTextures::Direct([tex.clone(), tex]);
    }
    let y_desc = pipeline::descriptor(width, height, plane_formats[0]);
    let uv_desc = pipeline::descriptor(width / 2, height / 2, plane_formats[1]);
    let y = device.texture_from_d3d12_plane(resource.clone(), &y_desc, initial_state, 0);
    let uv = device.texture_from_d3d12_plane(resource.clone(), &uv_desc, initial_state, 1);
    CachedSourceTextures::Direct([y, uv])
}

/// Encodes copy command(s) from cached `source` (`array_slice` of `array_size`) into `owned` on
/// `encoder`, supporting single-plane (`BGRA8`/`RGBA16F`) and biplanar (`NV12`/`P010`) textures.
pub(super) fn encode_resource_copy(
    encoder: &mut rune_gpu::CommandEncoder,
    source: &CachedSourceTextures,
    size: [u32; 2],
    array_size: u32,
    array_slice: u32,
    owned: &[rune_gpu::Texture; 2],
) {
    let [width, height] = size;
    let copy_extent = |w, h| rune_gpu::Extent3d {
        width: w,
        height: h,
        depth_or_array_layers: 1,
    };
    match source {
        CachedSourceTextures::Single(src) => {
            if array_size == 1 {
                encoder.copy_texture_to_texture(
                    src.as_image_copy(),
                    owned[0].as_image_copy(),
                    copy_extent(width, height),
                );
                encoder.transition_resources(
                    std::iter::empty(),
                    std::iter::once(rune_gpu::TextureTransition {
                        texture: src,
                        selector: None,
                        state: rune_gpu::TextureUses::PRESENT,
                    }),
                );
            } else {
                encoder.copy_texture_to_texture(
                    rune_gpu::TexelCopyTextureInfo {
                        texture: src,
                        mip_level: 0,
                        origin: rune_gpu::Origin3d {
                            x: 0,
                            y: 0,
                            z: array_slice,
                        },
                        aspect: rune_gpu::TextureAspect::All,
                    },
                    owned[0].as_image_copy(),
                    copy_extent(width, height),
                );
            }
        }
        CachedSourceTextures::Biplanar([src_y, src_uv]) => {
            let (cw, ch) = (width / 2, height / 2);
            encoder.copy_texture_to_texture(
                rune_gpu::TexelCopyTextureInfo {
                    texture: src_y,
                    mip_level: 0,
                    origin: rune_gpu::Origin3d {
                        x: 0,
                        y: 0,
                        z: array_slice,
                    },
                    aspect: rune_gpu::TextureAspect::All,
                },
                owned[0].as_image_copy(),
                copy_extent(width, height),
            );
            encoder.copy_texture_to_texture(
                rune_gpu::TexelCopyTextureInfo {
                    texture: src_uv,
                    mip_level: 0,
                    origin: rune_gpu::Origin3d {
                        x: 0,
                        y: 0,
                        z: array_slice,
                    },
                    aspect: rune_gpu::TextureAspect::All,
                },
                owned[1].as_image_copy(),
                copy_extent(cw, ch),
            );
        }
        CachedSourceTextures::Direct(_) => {
            debug_assert!(false, "direct-sampled wrapper passed to encode_resource_copy");
        }
    }
}
