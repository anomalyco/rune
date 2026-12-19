//! Per-surface pooled `rune_gpu::Texture` ring (2 slots in synchronous steady state, growing lazily to
//! at most 3 when pipelined GPU submissions or `ImportedSurface` leases overlap) and optional
//! dirty-rectangle sub-uploads for [`Source::Bytes`](super::super::Source::Bytes) frames.

mod upload;

use super::super::{ByteFrame, ByteFrameDelta, Format, Frame};
use super::supports_16bit_unorm;
use std::collections::VecDeque;
use std::sync::{Arc, Weak};
#[cfg(all(test, not(target_arch = "wasm32")))]
pub(super) use upload::can_use_direct_pitch;
use upload::{UploadPlan, byte_slot_residency, plan_subrect_upload};
pub(in crate::native_surface::pipeline) use upload::{
    byte_plane_formats, clamp_dirty_rect, create_byte_textures, write_byte_frame_rect,
};

const MAX_BYTE_RING_SLOTS: usize = 3;
const MAX_TRANSITIONS: usize = 2;

#[derive(Clone)]
struct FrameDelta {
    from_id: u64,
    to_id: u64,
    rects: Arc<[[u32; 4]]>,
}

struct ByteSlot {
    textures: [rune_gpu::Texture; 2],
    frame: Weak<Frame>,
    plane_ptrs: [usize; 2],
    plane_lens: [usize; 2],
    frame_id: Option<u64>,
    staging_lost: u64,
    in_use: Weak<()>,
    exported: bool,
    #[cfg(target_arch = "wasm32")]
    owned: Arc<super::imported::OwnedPlanes>,
}

impl ByteSlot {
    #[inline]
    fn matches_frame(&self, frame: &Arc<Frame>, b: &ByteFrame, staging_lost: u64) -> bool {
        self.staging_lost == staging_lost
            && self.plane_ptrs == [b.planes[0].as_ptr().addr(), b.planes[1].as_ptr().addr()]
            && self.plane_lens == [b.planes[0].len(), b.planes[1].len()]
            && self
                .frame
                .upgrade()
                .is_some_and(|cached| Arc::ptr_eq(&cached, frame))
    }
}

struct ByteSurfaceRing {
    surface: usize,
    size: [u32; 2],
    format: Format,
    slots: Vec<ByteSlot>,
    last_frame_id: Option<u64>,
    last_staging_lost: u64,
    transitions: VecDeque<FrameDelta>,
    last_import_frame_gen: u64,
}

pub(in crate::native_surface::pipeline) struct UploadedByteSlot {
    pub(in crate::native_surface::pipeline) textures: [rune_gpu::Texture; 2],
    pub(in crate::native_surface::pipeline) lease: Option<Arc<()>>,
    pub(in crate::native_surface::pipeline) reusable: bool,
    pub(in crate::native_surface::pipeline) retired_texture: Option<rune_gpu::Texture>,
    #[cfg(target_arch = "wasm32")]
    pub(in crate::native_surface::pipeline) owned: Option<Arc<super::imported::OwnedPlanes>>,
}

/// Per-renderer `rune_gpu::Texture` ring pool and sub-rectangle packing scratch for [`ByteFrame`]
/// uploads.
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

#[cfg_attr(all(target_arch = "wasm32", target_os = "unknown", not(feature = "web-surface")), allow(dead_code))]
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

    /// True iff `surface` has an initialized ring in this pool.
    pub(in crate::native_surface::pipeline) fn contains(&self, surface: usize) -> bool {
        self.rings.iter().any(|r| r.surface == surface)
    }

    /// True iff `surface`'s ring currently holds an uploaded slot matching `frame`'s exact
    /// allocation, plane buffers, and `staging_lost` counter.
    pub(in crate::native_surface::pipeline) fn is_frame_valid(
        &self,
        surface: usize,
        frame: &Arc<Frame>,
        b: &ByteFrame,
        staging_lost: u64,
    ) -> bool {
        self.rings
            .iter()
            .find(|r| r.surface == surface)
            .is_some_and(|ring| {
                ring.slots
                    .iter()
                    .any(|s| s.matches_frame(frame, b, staging_lost))
            })
    }

    pub(in crate::native_surface::pipeline) fn mark_exported(
        &mut self,
        surface: usize,
        tex0: &rune_gpu::Texture,
    ) {
        if let Some(ring) = self.rings.iter_mut().find(|r| r.surface == surface) {
            for slot in &mut ring.slots {
                if &slot.textures[0] == tex0 {
                    slot.exported = true;
                    #[cfg(target_arch = "wasm32")]
                    slot.owned.mark_exported();
                }
            }
        }
    }

    pub(in crate::native_surface::pipeline) fn is_exported(
        &self,
        surface: usize,
        tex0: &rune_gpu::Texture,
    ) -> bool {
        self.rings
            .iter()
            .find(|r| r.surface == surface)
            .is_some_and(|ring| {
                ring.slots
                    .iter()
                    .any(|s| s.exported && &s.textures[0] == tex0)
            })
    }

    /// Shrinks idle shown surfaces' rings down to 1 resident slot and unshown uncached rings down
    /// to 0 while preserving actively leased (`in_use.strong_count() > 0`) or cached slots,
    /// pushing evicted primary textures to `evicted_out` so `Prepared::binds` releases their bind
    /// groups from VRAM.
    pub(in crate::native_surface::pipeline) fn trim_unused(
        &mut self,
        current_frame_gen: u64,
        is_shown: impl Fn(usize) -> bool,
        mut is_cached_tex: impl FnMut(&rune_gpu::Texture) -> bool,
        evicted_out: &mut Vec<rune_gpu::Texture>,
    ) {
        self.scratch = Vec::new();
        for ring in &mut self.rings {
            let shown = is_shown(ring.surface);
            if shown && ring.last_import_frame_gen >= current_frame_gen {
                continue;
            }
            if shown && ring.slots.len() <= 1 {
                continue;
            }
            let pinned_count = ring
                .slots
                .iter()
                .filter(|s| s.in_use.strong_count() > 0 || is_cached_tex(&s.textures[0]))
                .count();
            let mut idle_to_keep = usize::from(shown && pinned_count == 0);
            let before = ring.slots.len();
            ring.slots.retain(|slot| {
                if slot.in_use.strong_count() > 0 || is_cached_tex(&slot.textures[0]) {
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
                ring.transitions.clear();
            }
        }
        self.rings.retain(|ring| !ring.slots.is_empty());
        self.rings.shrink_to_fit();
    }

    pub(in crate::native_surface::pipeline) fn idle_residency(&self) -> (u64, u32) {
        let (mut bytes, mut planes) = (0u64, 0u32);
        for ring in &self.rings {
            for slot in &ring.slots {
                if slot.in_use.strong_count() == 0 {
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
            .map(|r| (r.surface, r.slots.len()))
            .collect()
    }

    #[allow(clippy::too_many_arguments)]
    pub(in crate::native_surface::pipeline) fn upload_frame(
        &mut self,
        device: &rune_gpu::Device,
        queue: &rune_gpu::Queue,
        staging: Option<&rune_staging::Staging>,
        current_frame_gen: u64,
        surface: usize,
        frame: &Arc<Frame>,
        b: &ByteFrame,
        delta: Option<&ByteFrameDelta>,
        for_export: bool,
    ) -> Result<UploadedByteSlot, String> {
        if matches!(b.format, Format::P010Video | Format::P010Full) && !supports_16bit_unorm(device)
        {
            return Err(
                "10-bit P010 upload requires rune_gpu::Features::TEXTURE_FORMAT_16BIT_NORM on wgpu devices"
                    .into(),
            );
        }
        let size = [b.width, b.height];
        let frame_id = frame.id;
        let layout = byte_plane_formats(b.format);
        let (formats, biplanar, transform) = (layout.formats, layout.biplanar, layout.transform);
        let plane0_stride = frame.plane0_stride_bytes();
        let staging_lost = staging.map_or(0, rune_staging::Staging::lost);
        let plane_ptrs = [b.planes[0].as_ptr().addr(), b.planes[1].as_ptr().addr()];
        let plane_lens = [b.planes[0].len(), b.planes[1].len()];

        let ring_idx = match self.rings.iter().position(|r| r.surface == surface) {
            Some(i) => i,
            None => {
                self.rings.push(ByteSurfaceRing {
                    surface,
                    size,
                    format: b.format,
                    slots: Vec::new(),
                    last_frame_id: None,
                    last_staging_lost: staging_lost,
                    transitions: VecDeque::new(),
                    last_import_frame_gen: current_frame_gen,
                });
                self.rings.len() - 1
            }
        };
        let ring = &mut self.rings[ring_idx];
        if ring.size != size || ring.format != b.format {
            ring.size = size;
            ring.format = b.format;
            ring.slots.clear();
            ring.last_frame_id = None;
            ring.last_staging_lost = staging_lost;
            ring.transitions.clear();
        }
        if ring.last_staging_lost != staging_lost {
            ring.transitions.clear();
            ring.last_frame_id = None;
            ring.last_staging_lost = staging_lost;
        }

        // 1. Exact `Arc<Frame>` + plane buffer + `staging_lost` identity hit (never `frame_id` alone).
        if let Some(existing) = ring
            .slots
            .iter_mut()
            .find(|s| s.matches_frame(frame, b, staging_lost))
        {
            existing.exported |= for_export;
            #[cfg(target_arch = "wasm32")]
            if for_export {
                existing.owned.mark_exported();
            }
            let lease = existing.in_use.upgrade().unwrap_or_else(|| {
                let fresh = Arc::new(());
                existing.in_use = Arc::downgrade(&fresh);
                fresh
            });
            let reusable = !existing.exported;
            let textures = existing.textures.clone();
            #[cfg(target_arch = "wasm32")]
            let owned = Some(Arc::clone(&existing.owned));
            ring.last_import_frame_gen = current_frame_gen;
            return Ok(UploadedByteSlot {
                textures,
                lease: Some(lease),
                reusable,
                retired_texture: None,
                #[cfg(target_arch = "wasm32")]
                owned,
            });
        }

        // 2. Prefer an idle, unexported slot reusable in-place (rotates to back for even LRU cycling).
        let mut retired_texture = None;
        let (slot_idx, reuse_in_place) = if let Some(i) = ring
            .slots
            .iter()
            .position(|s| !s.exported && s.in_use.strong_count() == 0)
        {
            ring.slots[i..].rotate_left(1);
            (Some(ring.slots.len() - 1), true)
        } else if ring.slots.len() < MAX_BYTE_RING_SLOTS {
            (None, false)
        } else if let Some(i) = ring.slots.iter().position(|s| s.in_use.strong_count() == 0) {
            let [t0, _] = ring.slots.remove(i).textures;
            retired_texture = Some(t0);
            (None, false)
        } else {
            // All MAX_BYTE_RING_SLOTS are actively held: allocate a one-shot unpooled texture.
            let (textures, _created) =
                create_byte_textures(device, b.width, b.height, formats, biplanar);
            #[cfg(test)]
            {
                self.allocated_textures += _created;
            }
            let _texels = write_byte_frame_rect(
                queue,
                staging,
                &mut self.scratch,
                &textures,
                b,
                plane0_stride,
                transform,
                [0, 0, b.width, b.height],
            );
            #[cfg(test)]
            {
                self.full_uploads += 1;
                self.uploaded_luma_texels += _texels;
            }
            ring.last_import_frame_gen = current_frame_gen;
            #[cfg(target_arch = "wasm32")]
            let owned = (!for_export)
                .then(|| super::imported::OwnedPlanes::new(textures.clone(), false));
            return Ok(UploadedByteSlot {
                textures,
                lease: None,
                reusable: false,
                retired_texture: None,
                #[cfg(target_arch = "wasm32")]
                owned,
            });
        };

        let slot_prev_id = if reuse_in_place {
            slot_idx
                .and_then(|idx| ring.slots.get(idx))
                .filter(|s| s.staging_lost == staging_lost)
                .and_then(|s| s.frame_id)
        } else {
            None
        };
        let textures = if reuse_in_place {
            ring.slots[slot_idx.expect("checked in-place slot")]
                .textures
                .clone()
        } else {
            let (tex, _created) =
                create_byte_textures(device, b.width, b.height, formats, biplanar);
            #[cfg(test)]
            {
                self.allocated_textures += _created;
            }
            tex
        };

        match plan_subrect_upload(
            slot_prev_id,
            &ring.transitions,
            delta,
            frame_id,
            b.width,
            b.height,
            biplanar,
        ) {
            UploadPlan::None => {}
            UploadPlan::Full => {
                let _texels = write_byte_frame_rect(
                    queue,
                    staging,
                    &mut self.scratch,
                    &textures,
                    b,
                    plane0_stride,
                    transform,
                    [0, 0, b.width, b.height],
                );
                #[cfg(test)]
                {
                    self.full_uploads += 1;
                    self.uploaded_luma_texels += _texels;
                }
            }
            UploadPlan::SubRects {
                first,
                second,
                third,
            } => {
                let mut _texels = 0u64;
                for &r in first.iter().chain(second.iter()).chain(third.iter()) {
                    _texels += write_byte_frame_rect(
                        queue,
                        staging,
                        &mut self.scratch,
                        &textures,
                        b,
                        plane0_stride,
                        transform,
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

        let lease = Arc::new(());
        #[cfg(target_arch = "wasm32")]
        let slot_owned = match slot_idx {
            Some(idx) => {
                let existing = &ring.slots[idx].owned;
                if for_export {
                    existing.mark_exported();
                }
                Arc::clone(existing)
            }
            None => super::imported::OwnedPlanes::new(textures.clone(), for_export),
        };
        let new_slot = ByteSlot {
            textures: textures.clone(),
            frame: Arc::downgrade(frame),
            plane_ptrs,
            plane_lens,
            frame_id: Some(frame_id),
            staging_lost,
            in_use: Arc::downgrade(&lease),
            exported: for_export,
            #[cfg(target_arch = "wasm32")]
            owned: Arc::clone(&slot_owned),
        };
        match slot_idx {
            Some(idx) => ring.slots[idx] = new_slot,
            None => ring.slots.push(new_slot),
        }

        match delta {
            Some(d)
                if d.predecessor_frame_id.is_some()
                    && d.predecessor_frame_id != Some(frame_id)
                    && d.predecessor_frame_id == ring.last_frame_id
                    && d.dirty_rects.is_some() =>
            {
                if ring.transitions.len() >= MAX_TRANSITIONS {
                    ring.transitions.pop_front();
                }
                ring.transitions.push_back(FrameDelta {
                    from_id: d.predecessor_frame_id.expect("checked"),
                    to_id: frame_id,
                    rects: d.dirty_rects.clone().expect("checked"),
                });
            }
            _ => ring.transitions.clear(),
        }
        ring.last_frame_id = Some(frame_id);
        ring.last_staging_lost = staging_lost;
        ring.last_import_frame_gen = current_frame_gen;
        if self.scratch.capacity() > 256 * 1024 {
            self.scratch.clear();
            self.scratch.shrink_to(64 * 1024);
        }
        Ok(UploadedByteSlot {
            textures,
            lease: Some(lease),
            reusable: !for_export,
            retired_texture,
            #[cfg(target_arch = "wasm32")]
            owned: Some(slot_owned),
        })
    }
}
