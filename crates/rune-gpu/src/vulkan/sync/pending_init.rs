//! Pure, GPU-free predicates and submission-order planning for skipping redundant Vulkan texture
//! zero-initialization clears when the very first submitted operation overwrites the entire image.

#![forbid(unsafe_code)]

use std::collections::hash_map::Entry;

use rune_alloc::SmallBuf;
use rune_core::FxHashMap;

use super::submit::INLINE_SUBMIT_SCRATCH;
use crate::types::{Extent3d, Origin3d, TextureAspect, TextureDimension, TextureFormat};
use crate::vulkan::copy_check::CopyTextureMeta;
use crate::vulkan::device::ImageAccessState;
use crate::vulkan::vk_ffi as vk;

const LOAD_OP_CLEAR: u8 = 1;
const STATE_UNSEEN: u8 = 0;
const STATE_PROVISIONAL_SKIP: u8 = 1;
const STATE_MUST_INIT: u8 = 2;
const STATE_SKIP: u8 = 3;

#[inline]
fn is_single_subresource_meta(tex: CopyTextureMeta) -> bool {
    tex.mip_level_count == 1
        && tex.array_layer_count == 1
        && tex.sample_count == 1
        && tex.size.width > 0
        && tex.size.height > 0
        && tex.size.depth_or_array_layers > 0
        && (tex.dimension == TextureDimension::D3 || tex.size.depth_or_array_layers == 1)
}

/// Returns `true` only when a single-mip, single-layer, single-sample color copy covers every
/// texel (or compressed block) of `tex` across `TextureAspect::All`.
///
/// Depth/stencil, multi-planar, multisampled, multi-mip, multi-layer, partial, zero-extent, and
/// non-block-aligned copies return `false` so lazy zero-initialization stays enabled.
#[must_use]
pub(crate) fn is_full_texture_overwrite(
    tex: CopyTextureMeta,
    mip_level: u32,
    origin: Origin3d,
    extent: Extent3d,
    aspect: TextureAspect,
) -> bool {
    if !is_single_subresource_meta(tex)
        || mip_level != 0
        || aspect != TextureAspect::All
        || tex.format.is_multi_planar_format()
        || tex.format.is_depth_stencil_format()
    {
        return false;
    }
    let (bw, bh) = tex.format.block_dimensions();
    if bw == 0
        || bh == 0
        || !tex.size.width.is_multiple_of(bw)
        || !tex.size.height.is_multiple_of(bh)
    {
        return false;
    }
    origin == Origin3d::ZERO && extent == tex.size
}

/// Returns `true` only when a `copy_texture_to_texture` call has valid, matching source and
/// destination aspects for compatible formats and overwrites the entire destination texture.
#[must_use]
pub(crate) fn is_full_texture_copy_overwrite(
    src_format: TextureFormat,
    src_aspect: TextureAspect,
    dst: CopyTextureMeta,
    dst_mip: u32,
    dst_origin: Origin3d,
    extent: Extent3d,
    dst_aspect: TextureAspect,
) -> bool {
    let (Some(src_af), Some(dst_af)) = (
        src_format.aspect_specific_format(src_aspect),
        dst.format.aspect_specific_format(dst_aspect),
    ) else {
        return false;
    };
    src_aspect == dst_aspect
        && src_af.remove_srgb_suffix() == dst_af.remove_srgb_suffix()
        && is_full_texture_overwrite(dst, dst_mip, dst_origin, extent, dst_aspect)
}

/// Returns the `srcStageMask` for a recorded image layout barrier.
///
/// A command buffer's first `UNDEFINED -> dst` discard transition starting from an empty
/// `UNDEFINED` snapshot (`TOP_OF_PIPE` or empty stage, empty access) uses `ALL_COMMANDS` instead of
/// `TOP_OF_PIPE` so a submit-time `VkMemoryBarrier` (`dstStageMask = ALL_COMMANDS`) forms a valid
/// Vulkan execution dependency chain into the layout transition when an earlier submission or
/// command buffer touched the image (`TOP_OF_PIPE` would not intersect `ALL_COMMANDS`).
#[inline]
#[must_use]
pub(crate) fn discard_transition_src_stage(
    is_first: bool,
    prev: ImageAccessState,
) -> vk::PipelineStageFlags {
    if is_first
        && prev.layout == vk::ImageLayout::UNDEFINED
        && prev.access.is_empty()
        && (prev.stage.is_empty() || prev.stage == vk::PipelineStageFlags::TOP_OF_PIPE)
    {
        vk::PipelineStageFlags::ALL_COMMANDS
    } else {
        prev.stage
    }
}

/// Returns `true` only when a validated `clear_texture` subresource range covers the entire
/// single-mip, single-layer, single-sample uncompressed image across `TextureAspect::All`.
#[must_use]
pub(crate) fn is_full_texture_clear_range(
    tex: CopyTextureMeta,
    base_mip: u32,
    mip_count: u32,
    base_layer: u32,
    layer_count: u32,
    aspect: TextureAspect,
) -> bool {
    is_single_subresource_meta(tex)
        && base_mip == 0
        && mip_count == 1
        && base_layer == 0
        && layer_count == 1
        && aspect == TextureAspect::All
        && !tex.format.is_multi_planar_format()
        && !tex.format.is_compressed()
}

/// Returns `true` when `format` is a depth/stencil format and every aspect present in `format` uses
/// `LoadOp::Clear` (`load_op_code == 1`).
#[must_use]
pub(crate) fn depth_stencil_clears_all_aspects(
    format: TextureFormat,
    depth_load: u8,
    stencil_load: u8,
) -> bool {
    format.is_depth_stencil_format()
        && (!format.has_depth_aspect() || depth_load == LOAD_OP_CLEAR)
        && (!format.has_stencil_aspect() || stencil_load == LOAD_OP_CLEAR)
}

/// Returns `true` when a render-pass attachment view covers the entire single-mip, single-layer,
/// single-sample 2D texture across all aspects and `clears_all_aspects` is `true`.
#[must_use]
pub(crate) fn is_full_attachment_clear(
    tex: CopyTextureMeta,
    view_format: TextureFormat,
    view_base_mip: u32,
    view_mip_count: u32,
    view_base_layer: u32,
    view_layer_count: u32,
    view_extent: Extent3d,
    clears_all_aspects: bool,
) -> bool {
    clears_all_aspects
        && tex.dimension == TextureDimension::D2
        && is_single_subresource_meta(tex)
        && view_base_mip == 0
        && view_mip_count == 1
        && view_base_layer == 0
        && view_layer_count == 1
        && view_extent == tex.size
        && !tex.format.is_multi_planar_format()
        && !tex.format.is_compressed()
        && view_format.remove_srgb_suffix() == tex.format.remove_srgb_suffix()
}

/// Summary of one subresource transition recorded inside a finished command buffer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct InitTouch {
    pub(crate) tex_key: usize,
    pub(crate) first_use_full_overwrite: bool,
}

enum PendingKeyStates {
    Inline(SmallBuf<(usize, u8), INLINE_SUBMIT_SCRATCH>),
    Heap(FxHashMap<usize, u8>),
}

impl PendingKeyStates {
    #[inline]
    const fn new() -> Self {
        Self::Inline(SmallBuf::new())
    }

    #[inline]
    fn insert_unseen(&mut self, key: usize) -> bool {
        match self {
            Self::Inline(entries) => {
                if entries.iter().any(|&(k, _)| k == key) {
                    return false;
                }
                if entries.len() < INLINE_SUBMIT_SCRATCH {
                    entries.push((key, STATE_UNSEEN));
                    return true;
                }
            }
            Self::Heap(map) => match map.entry(key) {
                Entry::Occupied(_) => return false,
                Entry::Vacant(e) => {
                    e.insert(STATE_UNSEEN);
                    return true;
                }
            },
        }
        self.spill_to_heap(key);
        true
    }

    #[cold]
    #[inline(never)]
    fn spill_to_heap(&mut self, key: usize) {
        let Self::Inline(entries) = self else {
            unreachable!("spill_to_heap is only called while inline");
        };
        let mut map = FxHashMap::default();
        map.reserve(entries.len() + 1);
        for &(k, v) in entries.iter() {
            map.insert(k, v);
        }
        map.insert(key, STATE_UNSEEN);
        *self = Self::Heap(map);
    }

    #[inline]
    fn get_mut(&mut self, key: usize) -> Option<&mut u8> {
        match self {
            Self::Inline(entries) => entries
                .iter_mut()
                .find_map(|entry| (entry.0 == key).then_some(&mut entry.1)),
            Self::Heap(map) => map.get_mut(&key),
        }
    }

    fn into_skipped(self) -> SkippedPendingInits {
        let mut skipped = SkippedPendingInits::empty();
        match self {
            Self::Inline(entries) => {
                for &(key, state) in entries.iter() {
                    if state == STATE_SKIP {
                        skipped.insert(key);
                    }
                }
            }
            Self::Heap(map) => {
                for (key, state) in map {
                    if state == STATE_SKIP {
                        skipped.insert(key);
                    }
                }
            }
        }
        skipped
    }
}

/// Set of `VulkanTextureInner` pointer keys whose initial lazy zero-clear is omitted for the
/// current submission because the first submitted operation touching each texture overwrites it.
///
/// Stays inline without heap allocation for up to [`INLINE_SUBMIT_SCRATCH`] skipped textures.
pub(crate) enum SkippedPendingInits {
    Inline(SmallBuf<usize, INLINE_SUBMIT_SCRATCH>),
    Heap(FxHashMap<usize, ()>),
}

impl SkippedPendingInits {
    #[inline]
    #[must_use]
    pub(crate) const fn empty() -> Self {
        Self::Inline(SmallBuf::new())
    }

    #[inline]
    #[must_use]
    pub(crate) fn is_empty(&self) -> bool {
        match self {
            Self::Inline(entries) => entries.is_empty(),
            Self::Heap(map) => map.is_empty(),
        }
    }

    #[cfg(test)]
    #[must_use]
    pub(crate) fn len(&self) -> usize {
        match self {
            Self::Inline(entries) => entries.len(),
            Self::Heap(map) => map.len(),
        }
    }

    #[cfg(test)]
    #[must_use]
    pub(crate) fn spilled(&self) -> bool {
        matches!(self, Self::Heap(_))
    }

    #[inline]
    #[must_use]
    pub(crate) fn contains(&self, tex_key: usize) -> bool {
        match self {
            Self::Inline(entries) => entries.iter().any(|&k| k == tex_key),
            Self::Heap(map) => map.contains_key(&tex_key),
        }
    }

    fn insert(&mut self, tex_key: usize) {
        match self {
            Self::Inline(entries) => {
                if entries.iter().any(|&k| k == tex_key) {
                    return;
                }
                if entries.len() < INLINE_SUBMIT_SCRATCH {
                    entries.push(tex_key);
                    return;
                }
            }
            Self::Heap(map) => {
                map.insert(tex_key, ());
                return;
            }
        }
        let Self::Inline(entries) = self else {
            unreachable!("insert spill is only called while inline");
        };
        let mut map = FxHashMap::default();
        map.reserve(entries.len() + 1);
        for &k in entries.iter() {
            map.insert(k, ());
        }
        map.insert(tex_key, ());
        *self = Self::Heap(map);
    }
}

/// Returns the subset of `pending_keys` guaranteed to be fully overwritten by the first submitted
/// operation touching each texture in `batches` (ordered by submission index).
///
/// Within one command buffer, transitions are unordered across subresources, so any non-overwriting
/// transition for the same texture key disables skipping it. Across consecutive command buffers,
/// once an earlier command buffer commits a full overwrite, later reads or partial writes keep it
/// skipped. Encountering a command buffer with `has_raw_vk_cmd == true` stops scanning so all
/// still-unseen pending textures retain lazy zero-initialization.
#[must_use]
pub(crate) fn collect_skipped_pending_inits<K, B, T>(
    pending_keys: K,
    batches: B,
) -> SkippedPendingInits
where
    K: IntoIterator<Item = usize>,
    B: IntoIterator<Item = (bool, T)>,
    T: IntoIterator<Item = InitTouch>,
{
    let mut states = PendingKeyStates::new();
    let mut unseen = 0usize;
    for key in pending_keys {
        if states.insert_unseen(key) {
            unseen += 1;
        }
    }
    if unseen == 0 {
        return SkippedPendingInits::empty();
    }

    let mut provisional: SmallBuf<usize, INLINE_SUBMIT_SCRATCH> = SmallBuf::new();
    for (has_raw_vk_cmd, touches) in batches {
        if has_raw_vk_cmd {
            break;
        }
        for touch in touches {
            let Some(state) = states.get_mut(touch.tex_key) else {
                continue;
            };
            match *state {
                STATE_UNSEEN => {
                    unseen -= 1;
                    if touch.first_use_full_overwrite {
                        *state = STATE_PROVISIONAL_SKIP;
                        provisional.push(touch.tex_key);
                    } else {
                        *state = STATE_MUST_INIT;
                    }
                }
                STATE_PROVISIONAL_SKIP if !touch.first_use_full_overwrite => {
                    *state = STATE_MUST_INIT;
                }
                _ => {}
            }
        }
        for &key in provisional.iter() {
            if let Some(state) = states.get_mut(key)
                && *state == STATE_PROVISIONAL_SKIP
            {
                *state = STATE_SKIP;
            }
        }
        provisional.clear();
        if unseen == 0 {
            break;
        }
    }

    states.into_skipped()
}
