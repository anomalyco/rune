//! Per-generation Vulkan swapchain view cache for [`super::Surface`].
//!
//! Each configured [`SwapchainGeneration`] owns a fixed set of persistent `VkImage`s (typically
//! 2–4). Reusing one owning [`VulkanTextureViewInner`] (`vk::ImageView` + `view_id`) per
//! `(image_index, format)` eliminates per-frame `vkCreateImageView` / `vkDestroyImageView` churn
//! and lets `FramebufferCache` match the same `view_id` across frames, while every acquisition
//! keeps its own fresh [`VulkanTextureInner`] and monotonic `frame_live: Arc<AtomicBool>` so a
//! retained texture clone or unsubmitted command buffer from frame N can never become live again
//! on frame N+1.
//!
//! Entries are taken under `SurfaceInner::cached_views` (a strict leaf mutex) and dropped outside
//! all surface locks before swapchain reconfiguration, `unconfigure`, unpresented discard, or
//! `Surface::drop`.

use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use rune_alloc::SmallBuf;

use crate::types::{
    Extent3d, TextureDimension, TextureFormat, TextureUsages, TextureViewDescriptor,
};
use crate::vulkan::command::VulkanCommandBuffer;
use crate::vulkan::descriptors::{VulkanTextureView, VulkanTextureViewInner};
use crate::vulkan::device::{
    TextureMemoryKind, VulkanDevice, VulkanTexture, VulkanTextureInner,
};
use crate::vulkan::exports::resources::TextureView;
use crate::vulkan::swapchain::SwapchainGeneration;
use crate::vulkan::sync::is_stale_swapchain_inner;
use crate::vulkan::{lock_unpoison, state_for_layout, vk_ffi as vk};

use super::SurfaceTexture;

/// Maximum distinct format views retained per swapchain image (native format plus optional alias).
pub(super) const MAX_CACHED_VIEWS_PER_IMAGE: usize = 4;

type CachedViewEntry = (Option<TextureFormat>, Arc<VulkanTextureViewInner>);

/// Swapchain-generation-scoped cache of owning [`VulkanTextureViewInner`] handles keyed by
/// `(image_index, format_override)`.
///
/// `slots` is declared before `generation` so every cached view drops ahead of the owning
/// generation handle.
pub(super) struct SwapchainViewCache {
    slots: Vec<SmallBuf<CachedViewEntry, 2>>,
    generation: Arc<SwapchainGeneration>,
}

impl SwapchainViewCache {
    #[inline]
    pub(super) fn matches_generation(&self, generation: &Arc<SwapchainGeneration>) -> bool {
        Arc::ptr_eq(&self.generation, generation)
    }
}

/// Builds a fresh per-acquisition [`VulkanTexture`] wrapping an acquired swapchain `VkImage` with
/// its own monotonic `frame_live` flag and initial `subresource_states`.
pub(super) fn new_swapchain_texture(
    device: &VulkanDevice,
    generation: &Arc<SwapchainGeneration>,
    raw_image: vk::Image,
    format: TextureFormat,
    extent: Extent3d,
    usage: TextureUsages,
    view_formats: Arc<[TextureFormat]>,
    init_layout: vk::ImageLayout,
    frame_live: &Arc<AtomicBool>,
) -> VulkanTexture {
    VulkanTexture {
        inner: Arc::new(VulkanTextureInner {
            shared: Arc::clone(&device.shared),
            raw: raw_image,
            memory: TextureMemoryKind::Swapchain,
            format,
            extent,
            mip_level_count: 1,
            array_layer_count: 1,
            sample_count: 1,
            dimension: TextureDimension::D2,
            usage,
            subsampled: false,
            view_formats,
            view_components: vk::ComponentMapping::default(),
            view_aspect: None,
            ycbcr: None,
            subresource_states: Mutex::new(vec![state_for_layout(init_layout)]),
            transient_valid_aspects: None,
            last_used_serial: AtomicU64::new(0),
            swapchain_frame: Some((Arc::clone(generation), Arc::clone(frame_live))),
            _live: None,
        }),
    }
}

/// Returns `true` when `tex` belongs to a swapchain acquisition whose `frame_live` is `false`.
#[inline]
pub(super) fn is_stale_swapchain_texture(tex: &VulkanTexture) -> bool {
    is_stale_swapchain_inner(&tex.inner)
}

/// Returns `true` when `cb` records any swapchain reference to `img` from an already-ended
/// acquisition, preventing an unsubmitted stale command buffer from matching a re-acquired image.
pub(super) fn is_stale_swapchain_image(cb: &VulkanCommandBuffer, img: vk::Image) -> bool {
    let stale_v = |v: &VulkanTextureView| {
        v.inner.texture.as_ref().is_some_and(|t| t.raw == img && is_stale_swapchain_inner(t))
    };
    cb.uses.image_transitions.iter().any(|tr| tr.texture.raw() == img && is_stale_swapchain_texture(&tr.texture))
        || cb.uses.textures.iter().any(|t| t.raw() == img && is_stale_swapchain_texture(t))
        || cb.uses.views.iter().any(stale_v)
        || cb.uses.bind_groups.iter().any(|bg| bg.inner.bound_view_layouts.iter().any(|(v, _)| stale_v(v)))
}

fn owner_matches(owner: &VulkanTextureViewInner, raw_tex: &VulkanTexture) -> bool {
    Arc::ptr_eq(&owner.shared, &raw_tex.inner.shared)
        && owner.extent == raw_tex.extent()
        && owner.usage == raw_tex.usage()
        && owner.texture.as_ref().is_some_and(|t| t.raw == raw_tex.raw() && t.format == raw_tex.format())
}

/// Looks up or creates a cached whole-image 2D [`TextureView`] for `surface_texture`, binding the
/// returned view to `surface_texture.texture`'s own per-acquisition [`VulkanTextureInner`].
pub(super) fn cached_view(
    surface_texture: &SurfaceTexture,
    format: Option<TextureFormat>,
) -> TextureView {
    let key = format.filter(|&f| f != surface_texture.texture.format());
    let desc = TextureViewDescriptor { format: key, ..Default::default() };
    let Some(slot_idx) = surface_texture.cache_slot.map(|i| i as usize) else {
        return surface_texture.texture.create_view(&desc);
    };
    let Some(raw_tex) = surface_texture.texture.raw_vulkan() else {
        return surface_texture.texture.create_view(&desc);
    };
    let Some(frame_live) = surface_texture.frame_live.as_ref() else {
        return surface_texture.texture.create_view(&desc);
    };
    let Some((generation, _)) = raw_tex.inner.swapchain_frame.as_ref() else {
        return surface_texture.texture.create_view(&desc);
    };
    if !frame_live.load(Ordering::Acquire) {
        return surface_texture.texture.create_view(&desc);
    }

    if let Some(owner) = lookup_view(
        &surface_texture.inner.cached_views,
        frame_live,
        &surface_texture.inner.swapchain_gen,
        surface_texture.swapchain_gen,
        generation,
        slot_idx,
        raw_tex,
        key,
    ) {
        let raw = VulkanTextureView::from_cached_owner(owner, Arc::clone(&raw_tex.inner));
        return TextureView::from_raw(raw, surface_texture.texture.clone());
    }

    // Create and validate outside all surface mutexes; never cache invalid/failed/null views.
    let created = surface_texture.texture.create_view(&desc);
    let Some(created_owner) = created
        .raw
        .as_ref()
        .filter(|v| v.raw() != vk::ImageView::null())
        .map(|v| Arc::clone(&v.inner))
    else {
        return created;
    };
    if !frame_live.load(Ordering::Acquire) {
        return created;
    }

    let (winner, retired_cache, evicted) = insert_view(
        &surface_texture.inner.cached_views,
        frame_live,
        &surface_texture.inner.swapchain_gen,
        surface_texture.swapchain_gen,
        generation,
        slot_idx,
        raw_tex,
        key,
        created_owner,
    );
    drop((retired_cache, evicted));
    if let Some(existing) = winner {
        let raw = VulkanTextureView::from_cached_owner(existing, Arc::clone(&raw_tex.inner));
        return TextureView::from_raw(raw, surface_texture.texture.clone());
    }
    created
}

fn lookup_view(
    cache: &Mutex<Option<SwapchainViewCache>>,
    frame_live: &AtomicBool,
    current_gen: &AtomicU64,
    expected_gen: u64,
    generation: &Arc<SwapchainGeneration>,
    slot_idx: usize,
    raw_tex: &VulkanTexture,
    key: Option<TextureFormat>,
) -> Option<Arc<VulkanTextureViewInner>> {
    let guard = lock_unpoison(cache);
    if !frame_live.load(Ordering::Acquire) || current_gen.load(Ordering::Acquire) != expected_gen {
        return None;
    }
    let entry = guard.as_ref()?;
    if !entry.matches_generation(generation) {
        return None;
    }
    let slot = entry.slots.get(slot_idx)?;
    slot.iter()
        .find_map(|(fmt, owner)| (*fmt == key && owner_matches(owner, raw_tex)).then(|| Arc::clone(owner)))
}

fn insert_view(
    cache: &Mutex<Option<SwapchainViewCache>>,
    frame_live: &AtomicBool,
    current_gen: &AtomicU64,
    expected_gen: u64,
    generation: &Arc<SwapchainGeneration>,
    slot_idx: usize,
    raw_tex: &VulkanTexture,
    key: Option<TextureFormat>,
    created_owner: Arc<VulkanTextureViewInner>,
) -> (Option<Arc<VulkanTextureViewInner>>, Option<SwapchainViewCache>, Option<Arc<VulkanTextureViewInner>>) {
    let image_count = generation.images.len();
    let mut guard = lock_unpoison(cache);
    // Re-check liveness and generation under `cache` so an interleaved `invalidate_live_frame()`
    // can never be outraced by a zombie insert.
    if !frame_live.load(Ordering::Acquire)
        || current_gen.load(Ordering::Acquire) != expected_gen
        || slot_idx >= image_count
    {
        drop(guard);
        return (None, None, Some(created_owner));
    }
    let same_gen = guard.as_ref().is_some_and(|e| e.matches_generation(generation));
    let retired_cache = if same_gen { None } else { guard.take() };
    let entry = guard.get_or_insert_with(|| {
        let mut slots = Vec::with_capacity(image_count);
        slots.resize_with(image_count, SmallBuf::new);
        SwapchainViewCache { slots, generation: Arc::clone(generation) }
    });
    if entry.slots.len() < image_count {
        entry.slots.resize_with(image_count, SmallBuf::new);
    }
    let slot = &mut entry.slots[slot_idx];
    if let Some(pos) = slot.iter().position(|(fmt, _)| *fmt == key) {
        if owner_matches(&slot[pos].1, raw_tex) {
            let winner = Arc::clone(&slot[pos].1);
            drop(guard);
            return (Some(winner), retired_cache, Some(created_owner));
        }
        let replaced = core::mem::replace(&mut slot[pos].1, created_owner);
        drop(guard);
        return (None, retired_cache, Some(replaced));
    }
    let evicted = (slot.len() >= MAX_CACHED_VIEWS_PER_IMAGE).then(|| slot.remove(0).1);
    slot.push((key, created_owner));
    drop(guard);
    (None, retired_cache, evicted)
}

#[cfg(test)]
#[path = "surface_views_tests.rs"]
mod tests;