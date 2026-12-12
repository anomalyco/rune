//! Per-surface 2-slot `wgpu::Texture` ring and optional dirty-rectangle sub-uploads for
//! [`Source::Bytes`](super::super::Source::Bytes) frames.

use super::super::{ByteFrame, ByteFrameDirty, Format};
use super::{descriptor, supports_16bit_unorm};
use std::sync::Arc;

const BYTE_RING_SLOTS: usize = 2;

#[derive(Clone)]
struct FrameDelta {
    from_id: u64,
    to_id: u64,
    rects: Arc<[[u32; 4]]>,
}

struct ByteSlot {
    textures: [wgpu::Texture; 2],
    frame_id: Option<u64>,
    staging_lost: u64,
}

struct ByteSurfaceRing {
    surface: usize,
    size: [u32; 2],
    format: Format,
    slots: [Option<ByteSlot>; BYTE_RING_SLOTS],
    next: usize,
    last_frame_id: Option<u64>,
    last_transition: Option<FrameDelta>,
    last_import_frame_gen: u64,
}

/// Per-renderer 2-slot `wgpu::Texture` ring pool and sub-rectangle packing scratch for
/// [`ByteFrame`] uploads.
#[derive(Default)]
pub(in crate::native_surface::pipeline) struct ByteRingPool {
    rings: Vec<ByteSurfaceRing>,
    scratch: Vec<u8>,
    #[cfg(test)]
    pub(crate) allocated_textures: usize,
    #[cfg(test)]
    pub(crate) full_uploads: usize,
    #[cfg(test)]
    pub(crate) subrect_uploads: usize,
    #[cfg(test)]
    pub(crate) uploaded_luma_texels: u64,
}

pub(in crate::native_surface::pipeline) enum UploadPlan<'a> {
    None,
    Full,
    SubRects {
        first: &'a [[u32; 4]],
        second: &'a [[u32; 4]],
    },
}

#[inline]
pub(in crate::native_surface::pipeline) fn byte_plane_formats(
    format: Format,
) -> ([wgpu::TextureFormat; 2], bool, bool) {
    match format {
        Format::Bgra => {
            #[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
            {
                (
                    [
                        wgpu::TextureFormat::Rgba8Unorm,
                        wgpu::TextureFormat::Rgba8Unorm,
                    ],
                    false,
                    true,
                )
            }
            #[cfg(not(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video")))]
            {
                (
                    [
                        wgpu::TextureFormat::Bgra8Unorm,
                        wgpu::TextureFormat::Bgra8Unorm,
                    ],
                    false,
                    false,
                )
            }
        }
        Format::Rgba16Float => (
            [
                wgpu::TextureFormat::Rgba16Float,
                wgpu::TextureFormat::Rgba16Float,
            ],
            false,
            false,
        ),
        Format::Nv12Video | Format::Nv12Full => (
            [wgpu::TextureFormat::R8Unorm, wgpu::TextureFormat::Rg8Unorm],
            true,
            false,
        ),
        Format::P010Video | Format::P010Full => (
            [
                wgpu::TextureFormat::R16Unorm,
                wgpu::TextureFormat::Rg16Unorm,
            ],
            true,
            false,
        ),
    }
}

#[inline]
fn byte_slot_residency(textures: &[wgpu::Texture; 2]) -> (u64, u32) {
    let tex_bytes = |t: &wgpu::Texture| {
        let bpp = u64::from(t.format().block_copy_size(None).unwrap_or(4));
        u64::from(t.width())
            .saturating_mul(u64::from(t.height()))
            .saturating_mul(bpp)
    };
    let b0 = tex_bytes(&textures[0]);
    if textures[0] == textures[1] {
        (b0, 1)
    } else {
        (b0.saturating_add(tex_bytes(&textures[1])), 2)
    }
}

#[inline]
pub(in crate::native_surface::pipeline) fn clamp_dirty_rect(
    rect: [u32; 4],
    width: u32,
    height: u32,
) -> Option<[u32; 4]> {
    let x0 = rect[0].min(width);
    let y0 = rect[1].min(height);
    let w = rect[2].min(width.saturating_sub(x0));
    let h = rect[3].min(height.saturating_sub(y0));
    (w > 0 && h > 0).then_some([x0, y0, w, h])
}

#[allow(clippy::too_many_arguments)]
fn write_plane_rect(
    queue: &wgpu::Queue,
    staging: Option<&rune_staging::Staging>,
    scratch: &mut Vec<u8>,
    texture: &wgpu::Texture,
    plane: &[u8],
    plane_width: u32,
    bpp: usize,
    swizzle_bgra: bool,
    rect: [u32; 4],
) {
    let [x0, y0, w, h] = rect;
    if w == 0 || h == 0 {
        return;
    }
    let full_row = (plane_width as usize) * bpp;
    let sub_row = (w as usize) * bpp;
    let total_bytes = sub_row * (h as usize);
    let extent = wgpu::Extent3d {
        width: w,
        height: h,
        depth_or_array_layers: 1,
    };
    let origin = wgpu::Origin3d { x: x0, y: y0, z: 0 };
    if swizzle_bgra {
        scratch.clear();
        scratch.reserve(total_bytes);
        for row in 0..h as usize {
            let src_start = (y0 as usize + row) * full_row + (x0 as usize) * bpp;
            scratch.extend_from_slice(&plane[src_start..src_start + sub_row]);
        }
        for px in scratch.as_chunks_mut::<4>().0 {
            px.swap(0, 2);
        }
        if let Some(s) = staging {
            s.write_texture_rect(texture, x0, y0, w, h, &scratch[..total_bytes]);
        } else {
            queue.write_texture(
                wgpu::TexelCopyTextureInfo {
                    texture,
                    mip_level: 0,
                    origin,
                    aspect: wgpu::TextureAspect::All,
                },
                &scratch[..total_bytes],
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(sub_row as u32),
                    rows_per_image: None,
                },
                extent,
            );
        }
        return;
    }

    if x0 == 0 && w == plane_width {
        let start = (y0 as usize) * full_row;
        let end = start + total_bytes;
        if let Some(s) = staging {
            s.write_texture_rect(texture, 0, y0, w, h, &plane[start..end]);
        } else {
            queue.write_texture(
                wgpu::TexelCopyTextureInfo {
                    texture,
                    mip_level: 0,
                    origin,
                    aspect: wgpu::TextureAspect::All,
                },
                &plane[start..end],
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(full_row as u32),
                    rows_per_image: None,
                },
                extent,
            );
        }
        return;
    }

    if let Some(s) = staging {
        scratch.clear();
        scratch.reserve(total_bytes);
        for row in 0..h as usize {
            let src_start = (y0 as usize + row) * full_row + (x0 as usize) * bpp;
            scratch.extend_from_slice(&plane[src_start..src_start + sub_row]);
        }
        s.write_texture_rect(texture, x0, y0, w, h, &scratch[..total_bytes]);
    } else {
        let offset = ((y0 as usize) * full_row + (x0 as usize) * bpp) as u64;
        queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture,
                mip_level: 0,
                origin,
                aspect: wgpu::TextureAspect::All,
            },
            plane,
            wgpu::TexelCopyBufferLayout {
                offset,
                bytes_per_row: Some(full_row as u32),
                rows_per_image: None,
            },
            extent,
        );
    }
}

pub(in crate::native_surface::pipeline) fn write_byte_frame_rect(
    queue: &wgpu::Queue,
    staging: Option<&rune_staging::Staging>,
    scratch: &mut Vec<u8>,
    textures: &[wgpu::Texture; 2],
    b: &ByteFrame,
    swizzle_bgra: bool,
    rect: [u32; 4],
) -> u64 {
    let Some([x0, y0, w, h]) = clamp_dirty_rect(rect, b.width, b.height) else {
        return 0;
    };
    if let Some(bpp) = b.format.packed_bpp() {
        write_plane_rect(
            queue,
            staging,
            scratch,
            &textures[0],
            &b.planes[0],
            b.width,
            bpp,
            swizzle_bgra,
            [x0, y0, w, h],
        );
    } else if let Some(bpc) = b.format.biplanar_bpc() {
        write_plane_rect(
            queue,
            staging,
            scratch,
            &textures[0],
            &b.planes[0],
            b.width,
            bpc,
            false,
            [x0, y0, w, h],
        );
        let (cw, ch) = (b.width / 2, b.height / 2);
        let (cx0, cy0) = ((x0 / 2).min(cw), (y0 / 2).min(ch));
        let (cx1, cy1) = (
            x0.saturating_add(w).div_ceil(2).min(cw),
            y0.saturating_add(h).div_ceil(2).min(ch),
        );
        if cx1 > cx0 && cy1 > cy0 {
            write_plane_rect(
                queue,
                staging,
                scratch,
                &textures[1],
                &b.planes[1],
                cw,
                bpc * 2,
                false,
                [cx0, cy0, cx1 - cx0, cy1 - cy0],
            );
        }
    }
    u64::from(w) * u64::from(h)
}

pub(in crate::native_surface::pipeline) fn create_byte_textures(
    device: &wgpu::Device,
    width: u32,
    height: u32,
    formats: [wgpu::TextureFormat; 2],
    biplanar: bool,
) -> ([wgpu::Texture; 2], usize) {
    let mut d0 = descriptor(width, height, formats[0]);
    d0.usage |= wgpu::TextureUsages::COPY_DST;
    let t0 = device.create_texture(&d0);
    if biplanar {
        let mut d1 = descriptor(width / 2, height / 2, formats[1]);
        d1.usage |= wgpu::TextureUsages::COPY_DST;
        ([t0, device.create_texture(&d1)], 2)
    } else {
        ([t0.clone(), t0], 1)
    }
}

pub(in crate::native_surface::pipeline) fn plan_subrect_upload<'a>(
    slot_frame_id: Option<u64>,
    last_transition: Option<(u64, u64, &'a [[u32; 4]])>,
    dirty: Option<&'a ByteFrameDirty>,
    width: u32,
    height: u32,
) -> UploadPlan<'a> {
    let (Some(slot_id), Some(d)) = (slot_frame_id, dirty) else {
        return UploadPlan::Full;
    };
    let (Some(pred), Some(curr_rects)) = (d.predecessor_frame_id, d.dirty_rects.as_deref()) else {
        return UploadPlan::Full;
    };
    let (first, second): (&[[u32; 4]], &[[u32; 4]]) = if slot_id == pred {
        (curr_rects, &[])
    } else if let Some((_, _, prev_rects)) =
        last_transition.filter(|&(from_id, to_id, _)| from_id == slot_id && to_id == pred)
    {
        (prev_rects, curr_rects)
    } else {
        return UploadPlan::Full;
    };
    if first.len().saturating_add(second.len()) > 64 {
        return UploadPlan::Full;
    }
    let mut clamped_texels = 0u64;
    for &r in first.iter().chain(second.iter()) {
        if let Some([_, _, w, h]) = clamp_dirty_rect(r, width, height) {
            clamped_texels = clamped_texels.saturating_add(u64::from(w) * u64::from(h));
        }
    }
    if clamped_texels == 0 {
        return UploadPlan::None;
    }
    let full_texels = u64::from(width) * u64::from(height);
    if clamped_texels.saturating_mul(4) >= full_texels.saturating_mul(3) {
        UploadPlan::Full
    } else {
        UploadPlan::SubRects { first, second }
    }
}

#[cfg_attr(
    all(
        target_arch = "wasm32",
        target_os = "unknown",
        not(feature = "web-video")
    ),
    allow(dead_code)
)]
impl ByteRingPool {
    pub(in crate::native_surface::pipeline) fn retain(
        &mut self,
        mut keep: impl FnMut(usize) -> bool,
    ) {
        self.rings.retain(|r| keep(r.surface));
        if self.rings.is_empty() {
            self.scratch = Vec::new();
        }
    }

    pub(in crate::native_surface::pipeline) fn remove(&mut self, surface: usize) {
        self.rings.retain(|r| r.surface != surface);
        if self.rings.is_empty() {
            self.scratch = Vec::new();
        }
    }

    pub(in crate::native_surface::pipeline) fn clear(&mut self) {
        self.rings.clear();
        self.scratch = Vec::new();
    }

    /// Shrinks idle or unshown surfaces' 2-slot rings down to 1 resident slot and releases
    /// sub-rectangle packing scratch.
    pub(in crate::native_surface::pipeline) fn trim_unused(
        &mut self,
        current_frame_gen: u64,
        is_shown: impl Fn(usize) -> bool,
        mut is_cached_tex: impl FnMut(&wgpu::Texture) -> bool,
    ) {
        self.scratch = Vec::new();
        for ring in &mut self.rings {
            if is_shown(ring.surface) && ring.last_import_frame_gen >= current_frame_gen {
                continue;
            }
            let live_count = ring.slots.iter().filter(|s| s.is_some()).count();
            if live_count <= 1 {
                continue;
            }
            let drop_idx = ring
                .slots
                .iter()
                .position(|s| {
                    s.as_ref()
                        .is_some_and(|slot| !is_cached_tex(&slot.textures[0]))
                })
                .unwrap_or(ring.next % BYTE_RING_SLOTS);
            ring.slots[drop_idx] = None;
            ring.next = drop_idx;
            ring.last_transition = None;
        }
    }

    pub(in crate::native_surface::pipeline) fn idle_residency(
        &self,
        mut is_cached_tex: impl FnMut(&wgpu::Texture) -> bool,
    ) -> (u64, u32) {
        let (mut bytes, mut planes) = (0u64, 0u32);
        for ring in &self.rings {
            for slot in ring.slots.iter().flatten() {
                if !is_cached_tex(&slot.textures[0]) {
                    let (sb, sp) = byte_slot_residency(&slot.textures);
                    bytes = bytes.saturating_add(sb);
                    planes = planes.saturating_add(sp);
                }
            }
        }
        (bytes, planes)
    }

    #[cfg(test)]
    pub(crate) fn slot_counts(&self) -> Vec<(usize, usize)> {
        self.rings
            .iter()
            .map(|r| (r.surface, r.slots.iter().filter(|s| s.is_some()).count()))
            .collect()
    }

    #[allow(clippy::too_many_arguments)]
    pub(in crate::native_surface::pipeline) fn upload_frame(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        staging: Option<&rune_staging::Staging>,
        current_frame_gen: u64,
        surface: usize,
        frame_id: u64,
        b: &ByteFrame,
        dirty: Option<&ByteFrameDirty>,
    ) -> Result<[wgpu::Texture; 2], String> {
        if matches!(b.format, Format::P010Video | Format::P010Full) && !supports_16bit_unorm(device)
        {
            return Err(
                "10-bit P010 upload requires wgpu::Features::TEXTURE_FORMAT_16BIT_NORM on wgpu devices".into(),
            );
        }
        let size = [b.width, b.height];
        let (formats, biplanar, swizzle_bgra) = byte_plane_formats(b.format);
        let staging_lost = staging.map_or(0, rune_staging::Staging::lost);
        let ring_idx = match self.rings.iter().position(|r| r.surface == surface) {
            Some(i) => i,
            None => {
                self.rings.push(ByteSurfaceRing {
                    surface,
                    size,
                    format: b.format,
                    slots: [None, None],
                    next: 0,
                    last_frame_id: None,
                    last_transition: None,
                    last_import_frame_gen: current_frame_gen,
                });
                self.rings.len() - 1
            }
        };
        let ring = &mut self.rings[ring_idx];
        if ring.size != size || ring.format != b.format {
            ring.size = size;
            ring.format = b.format;
            ring.slots = [None, None];
            ring.next = 0;
            ring.last_frame_id = None;
            ring.last_transition = None;
        }
        if let Some(existing) = ring
            .slots
            .iter()
            .flatten()
            .find(|s| s.staging_lost == staging_lost && s.frame_id == Some(frame_id))
        {
            ring.last_import_frame_gen = current_frame_gen;
            return Ok(existing.textures.clone());
        }
        let slot_idx = ring.next % BYTE_RING_SLOTS;
        ring.next = (slot_idx + 1) % BYTE_RING_SLOTS;
        let slot_prev_id = ring.slots[slot_idx]
            .as_ref()
            .filter(|s| s.staging_lost == staging_lost)
            .and_then(|s| s.frame_id);
        let textures = match &ring.slots[slot_idx] {
            Some(slot) => slot.textures.clone(),
            None => {
                let (tex, _created) =
                    create_byte_textures(device, b.width, b.height, formats, biplanar);
                #[cfg(test)]
                {
                    self.allocated_textures += _created;
                }
                tex
            }
        };
        let prev_trans = ring
            .last_transition
            .as_ref()
            .map(|t| (t.from_id, t.to_id, t.rects.as_ref()));
        match plan_subrect_upload(slot_prev_id, prev_trans, dirty, b.width, b.height) {
            UploadPlan::None => {}
            UploadPlan::Full => {
                let _texels = write_byte_frame_rect(
                    queue,
                    staging,
                    &mut self.scratch,
                    &textures,
                    b,
                    swizzle_bgra,
                    [0, 0, b.width, b.height],
                );
                #[cfg(test)]
                {
                    self.full_uploads += 1;
                    self.uploaded_luma_texels += _texels;
                }
            }
            UploadPlan::SubRects { first, second } => {
                let mut _texels = 0u64;
                for &r in first.iter().chain(second.iter()) {
                    _texels += write_byte_frame_rect(
                        queue,
                        staging,
                        &mut self.scratch,
                        &textures,
                        b,
                        swizzle_bgra,
                        r,
                    );
                }
                #[cfg(test)]
                {
                    self.subrect_uploads += 1;
                    self.uploaded_luma_texels += _texels;
                }
            }
        }
        ring.slots[slot_idx] = Some(ByteSlot {
            textures: textures.clone(),
            frame_id: Some(frame_id),
            staging_lost,
        });
        ring.last_transition = match dirty {
            Some(d)
                if d.predecessor_frame_id.is_some()
                    && d.predecessor_frame_id == ring.last_frame_id
                    && d.dirty_rects.is_some() =>
            {
                Some(FrameDelta {
                    from_id: d.predecessor_frame_id.expect("checked"),
                    to_id: frame_id,
                    rects: d.dirty_rects.clone().expect("checked"),
                })
            }
            _ => None,
        };
        ring.last_frame_id = Some(frame_id);
        ring.last_import_frame_gen = current_frame_gen;
        if self.scratch.capacity() > 256 * 1024 {
            self.scratch.clear();
            self.scratch.shrink_to(64 * 1024);
        }
        Ok(textures)
    }
}
