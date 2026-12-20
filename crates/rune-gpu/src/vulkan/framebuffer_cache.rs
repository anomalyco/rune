//! Bounded, LRU-evicting per-device `VkFramebuffer` cache keyed by monotonic texture-view IDs.
//!
//! Entries hold `Arc<VulkanFramebufferInner>` without `Arc<VulkanDeviceShared>`, preserving the
//! cycle-free retirement invariant (P1-4). Recorded command encoders and unsubmitted command
//! buffers hold [`VulkanFramebuffer`] wrappers (which carry `Arc<VulkanDeviceShared>` alongside a
//! strong reference to `VulkanFramebufferInner`) so LRU eviction cannot retire a framebuffer that
//! is still waiting to be submitted.
//!
//! Lock ordering: `FramebufferCache::state` is a strict leaf lock. It is never held across
//! `vkCreateFramebuffer`, `vkDestroyFramebuffer`, `VulkanSync::retire_at`, or any other mutex.

use core::sync::atomic::{AtomicU64, Ordering};
use std::collections::hash_map::Entry;
use std::sync::{Arc, Mutex};

use rune_alloc::{SmallBuf, SmallVec};
use rune_core::FxHashMap;

use crate::vulkan::device::VulkanDeviceShared;
use crate::vulkan::query::validate::INLINE_PASS_ATTACHMENTS;
use crate::vulkan::sync::RetainedObject;
use crate::vulkan::vk_ffi as vk;
use crate::vulkan::{VulkanError, lock_unpoison};

/// Maximum number of `VkFramebuffer` handles kept resident in [`FramebufferCache`].
pub(crate) const MAX_CACHED_FRAMEBUFFERS: usize = 64;

/// Cache lookup key for a `VkFramebuffer`.
///
/// Keying by monotonic `view_id` rather than raw `VkImageView` handles eliminates ABA aliasing when
/// a driver recycles a destroyed `VkImageView` handle value for a newly created view.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct FramebufferKey {
    pub(crate) render_pass: vk::RenderPass,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) layers: u32,
    pub(crate) views: SmallVec<u64, INLINE_PASS_ATTACHMENTS>,
}

/// Cycle-free raw `VkFramebuffer` record shared between [`FramebufferCache`] and active
/// [`VulkanFramebuffer`] encoder/command-buffer retention handles.
pub(crate) struct VulkanFramebufferInner {
    pub(crate) raw: vk::Framebuffer,
    last_used_serial: AtomicU64,
}

impl VulkanFramebufferInner {
    #[inline]
    pub(crate) const fn new(raw: vk::Framebuffer) -> Self {
        Self { raw, last_used_serial: AtomicU64::new(0) }
    }

    #[inline]
    pub(crate) fn mark_used(&self, serial: u64) {
        self.last_used_serial.fetch_max(serial, Ordering::AcqRel);
    }

    #[inline]
    #[must_use]
    pub(crate) fn last_used_serial(&self) -> u64 {
        self.last_used_serial.load(Ordering::Acquire)
    }
}

/// Encoder/command-buffer retention wrapper around a cached `VkFramebuffer`.
///
/// Never stored inside [`FramebufferCache`] or `VulkanSync::retained`, so no `Arc` cycle with
/// `VulkanDeviceShared` can form. If the entry is evicted from the cache while an encoder or
/// command buffer still holds this wrapper, whichever drop brings the strong count from 1 to 0 via
/// `Arc::into_inner` retires the raw handle at `last_used_serial`.
pub(crate) struct VulkanFramebuffer {
    shared: Arc<VulkanDeviceShared>,
    inner: Option<Arc<VulkanFramebufferInner>>,
}

impl VulkanFramebuffer {
    #[inline]
    fn new(shared: &Arc<VulkanDeviceShared>, inner: Arc<VulkanFramebufferInner>) -> Self {
        Self { shared: Arc::clone(shared), inner: Some(inner) }
    }

    #[inline]
    #[must_use]
    pub(crate) fn raw(&self) -> vk::Framebuffer {
        self.inner.as_ref().expect("VulkanFramebuffer active before Drop").raw
    }

    #[inline]
    pub(crate) fn mark_used(&self, serial: u64) {
        if let Some(ref inner) = self.inner {
            inner.mark_used(serial);
        }
    }
}

impl Drop for VulkanFramebuffer {
    fn drop(&mut self) {
        if let Some(inner) = self.inner.take() {
            retire_if_last(&self.shared, inner);
        }
    }
}

#[inline]
fn retire_if_last(shared: &VulkanDeviceShared, fb: Arc<VulkanFramebufferInner>) {
    if let Some(inner) = Arc::into_inner(fb) {
        let used = inner.last_used_serial();
        shared.sync.retire_at(shared, used, RetainedObject::Framebuffer(inner.raw));
    }
}

struct CachedFramebuffer {
    inner: Arc<VulkanFramebufferInner>,
    access_tick: u64,
}

enum InsertOutcome {
    Inserted { inner: Arc<VulkanFramebufferInner>, evicted: Option<Arc<VulkanFramebufferInner>> },
    Duplicate { existing: Arc<VulkanFramebufferInner>, unused: vk::Framebuffer },
}

#[derive(Default)]
struct FramebufferCacheState {
    entries: FxHashMap<FramebufferKey, CachedFramebuffer>,
    by_view: FxHashMap<u64, SmallBuf<FramebufferKey, 2>>,
    clock: u64,
}

impl FramebufferCacheState {
    fn next_tick(&mut self) -> u64 {
        self.clock = self.clock.wrapping_add(1);
        self.clock
    }

    fn get(&mut self, key: &FramebufferKey) -> Option<Arc<VulkanFramebufferInner>> {
        let entry = self.entries.get_mut(key)?;
        self.clock = self.clock.wrapping_add(1);
        entry.access_tick = self.clock;
        Some(Arc::clone(&entry.inner))
    }

    fn insert_or_get(
        &mut self,
        key: FramebufferKey,
        created: vk::Framebuffer,
        capacity: usize,
    ) -> InsertOutcome {
        debug_assert!(capacity > 0);
        let tick = self.next_tick();
        if let Some(existing) = self.entries.get_mut(&key) {
            existing.access_tick = tick;
            return InsertOutcome::Duplicate {
                existing: Arc::clone(&existing.inner),
                unused: created,
            };
        }

        let evicted = if self.entries.len() >= capacity { self.evict_lru() } else { None };
        let inner = Arc::new(VulkanFramebufferInner::new(created));
        for &view_id in key.views.as_slice() {
            let bucket = self.by_view.entry(view_id).or_default();
            if !bucket.iter().any(|existing| existing == &key) {
                bucket.push(key.clone());
            }
        }
        self.entries.insert(key, CachedFramebuffer { inner: Arc::clone(&inner), access_tick: tick });
        InsertOutcome::Inserted { inner, evicted }
    }

    fn evict_lru(&mut self) -> Option<Arc<VulkanFramebufferInner>> {
        let victim_key = self
            .entries
            .iter()
            .min_by_key(|(_, entry)| entry.access_tick)
            .map(|(key, _)| key.clone())?;
        let victim = self.entries.remove(&victim_key)?;
        remove_key_from_index(&mut self.by_view, &victim_key);
        Some(victim.inner)
    }

    fn remove_view(&mut self, view_id: u64) -> SmallBuf<Arc<VulkanFramebufferInner>, 4> {
        let mut removed = SmallBuf::new();
        let Some(keys) = self.by_view.remove(&view_id) else {
            return removed;
        };
        for key in keys {
            if let Some(entry) = self.entries.remove(&key) {
                remove_key_from_index(&mut self.by_view, &key);
                removed.push(entry.inner);
            }
        }
        removed
    }

    fn drain_all(&mut self) -> Vec<vk::Framebuffer> {
        self.by_view.clear();
        self.entries.drain().map(|(_, entry)| entry.inner.raw).collect()
    }
}

fn remove_key_from_index(
    by_view: &mut FxHashMap<u64, SmallBuf<FramebufferKey, 2>>,
    key: &FramebufferKey,
) {
    for &view_id in key.views.as_slice() {
        if let Entry::Occupied(mut occ) = by_view.entry(view_id) {
            occ.get_mut().retain(|existing| existing != key);
            if occ.get().is_empty() {
                occ.remove();
            }
        }
    }
}

/// Thread-safe, bounded per-device cache of `VkFramebuffer` objects.
#[derive(Default)]
pub(crate) struct FramebufferCache {
    state: Mutex<FramebufferCacheState>,
}

impl FramebufferCache {
    #[must_use]
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Returns a cached [`VulkanFramebuffer`] matching `key`, creating one outside the cache mutex
    /// on miss.
    ///
    /// Callers must ensure `key.render_pass` and every `VkImageView` in `attachments` belong to
    /// `shared`, match `key.views` 1-to-1, and stay borrowed alive until this call returns so a
    /// concurrent `VulkanTextureViewInner::drop` cannot run `remove_view` ahead of insertion.
    pub(crate) fn get_or_create(
        &self,
        shared: &Arc<VulkanDeviceShared>,
        key: FramebufferKey,
        attachments: &[vk::ImageView],
    ) -> Result<VulkanFramebuffer, VulkanError> {
        debug_assert_eq!(key.views.len(), attachments.len());
        let hit = lock_unpoison(&self.state).get(&key);
        if let Some(hit) = hit {
            return Ok(VulkanFramebuffer::new(shared, hit));
        }

        let fb_info = vk::FramebufferCreateInfo {
            render_pass: key.render_pass,
            attachment_count: attachments.len() as u32,
            p_attachments: attachments.as_ptr(),
            width: key.width,
            height: key.height,
            layers: key.layers,
            ..Default::default()
        };
        // SAFETY: `render_pass` and `attachments` are live, device-matching handles validated by
        // `begin_render_pass_with_pre`, and `attachments` stays alive across `vkCreateFramebuffer`.
        let created = unsafe { shared.raw.create_framebuffer(&fb_info) }
            .map_err(|e| VulkanError::from_vk("vkCreateFramebuffer", e))?;

        let outcome =
            lock_unpoison(&self.state).insert_or_get(key, created, MAX_CACHED_FRAMEBUFFERS);
        match outcome {
            InsertOutcome::Inserted { inner, evicted } => {
                if let Some(evicted) = evicted {
                    retire_if_last(shared, evicted);
                }
                Ok(VulkanFramebuffer::new(shared, inner))
            }
            InsertOutcome::Duplicate { existing, unused } => {
                // SAFETY: `unused` was never inserted or returned, so no command buffer references it.
                unsafe { shared.raw.destroy_framebuffer(unused) };
                Ok(VulkanFramebuffer::new(shared, existing))
            }
        }
    }

    /// Removes every cached framebuffer referencing `view_id` and retires any handle no longer
    /// retained by an active encoder or unsubmitted command buffer strictly outside the cache lock.
    pub(crate) fn remove_view(&self, shared: &VulkanDeviceShared, view_id: u64) {
        let removed = lock_unpoison(&self.state).remove_view(view_id);
        for fb in removed {
            retire_if_last(shared, fb);
        }
    }

    /// Destroys all remaining cached `VkFramebuffer` handles during device teardown.
    ///
    /// Call strictly after `VulkanSync::shutdown` succeeds and before destroying `render_pass_cache`.
    pub(crate) fn destroy_all(&self, raw_device: &vk::Device) {
        let handles = lock_unpoison(&self.state).drain_all();
        for fb in handles {
            // SAFETY: queue is idle (or device lost), zero `VulkanFramebuffer` handles remain live,
            // and `raw_device` and cached render passes are still alive.
            unsafe { raw_device.destroy_framebuffer(fb) };
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use rune_alloc::SmallVec;

    use super::{
        FramebufferCache, FramebufferCacheState, FramebufferKey, InsertOutcome,
        MAX_CACHED_FRAMEBUFFERS, VulkanFramebuffer,
    };
    use crate::vulkan::descriptors::VulkanTextureViewInner;
    use crate::vulkan::vk_ffi as vk;

    fn make_key(rp: u64, width: u32, height: u32, layers: u32, views: &[u64]) -> FramebufferKey {
        let mut ids = SmallVec::with_capacity(views.len());
        ids.extend_from_slice(views);
        FramebufferKey { render_pass: vk::RenderPass::from_raw(rp), width, height, layers, views: ids }
    }

    #[test]
    fn framebuffer_cache_hit_miss_dimensions_and_duplicate_insert() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<FramebufferCache>();
        assert_send_sync::<VulkanFramebuffer>();

        let mut cache = FramebufferCacheState::default();
        let key = make_key(1, 800, 600, 1, &[10, 20]);
        assert!(cache.get(&key).is_none());

        let fb1 = vk::Framebuffer::from_raw(100);
        let InsertOutcome::Inserted { inner, evicted } = cache.insert_or_get(key.clone(), fb1, 8) else {
            panic!("expected fresh insert");
        };
        assert!(evicted.is_none());
        assert_eq!(inner.raw, fb1);

        let hit = cache.get(&key).expect("expected cache hit");
        assert!(Arc::ptr_eq(&inner, &hit));

        // Any differing key field misses.
        assert!(cache.get(&make_key(2, 800, 600, 1, &[10, 20])).is_none());
        assert!(cache.get(&make_key(1, 801, 600, 1, &[10, 20])).is_none());
        assert!(cache.get(&make_key(1, 800, 601, 1, &[10, 20])).is_none());
        assert!(cache.get(&make_key(1, 800, 600, 2, &[10, 20])).is_none());
        assert!(cache.get(&make_key(1, 800, 600, 1, &[20, 10])).is_none());
        assert!(cache.get(&make_key(1, 800, 600, 1, &[10])).is_none());

        // Concurrent insert winner is preserved and the duplicate handle is returned for destruction.
        let fb_dup = vk::Framebuffer::from_raw(101);
        let InsertOutcome::Duplicate { existing, unused } = cache.insert_or_get(key, fb_dup, 8) else {
            panic!("expected duplicate outcome");
        };
        assert!(Arc::ptr_eq(&inner, &existing));
        assert_eq!(unused, fb_dup);
        assert_eq!(cache.entries.len(), 1);
    }

    #[test]
    fn framebuffer_cache_remove_view_deduplicates_and_cleans_reverse_index() {
        let mut cache = FramebufferCacheState::default();
        let dup_key = make_key(1, 64, 64, 1, &[7, 7]);
        let fb_dup = vk::Framebuffer::from_raw(200);
        assert!(matches!(cache.insert_or_get(dup_key, fb_dup, 8), InsertOutcome::Inserted { .. }));
        assert_eq!(cache.by_view.get(&7).map(rune_alloc::SmallBuf::len), Some(1));

        let removed = cache.remove_view(7);
        assert_eq!(removed.len(), 1);
        assert_eq!(removed[0].raw, fb_dup);
        assert!(cache.entries.is_empty());
        assert!(cache.by_view.is_empty());
        assert!(cache.remove_view(999).is_empty());

        let k12 = make_key(1, 64, 64, 1, &[1, 2]);
        let k23 = make_key(1, 64, 64, 1, &[2, 3]);
        let fb12 = vk::Framebuffer::from_raw(201);
        let fb23 = vk::Framebuffer::from_raw(202);
        assert!(matches!(cache.insert_or_get(k12, fb12, 8), InsertOutcome::Inserted { .. }));
        assert!(matches!(cache.insert_or_get(k23.clone(), fb23, 8), InsertOutcome::Inserted { .. }));
        assert_eq!(cache.by_view.get(&2).map(rune_alloc::SmallBuf::len), Some(2));

        let removed_1 = cache.remove_view(1);
        assert_eq!(removed_1.len(), 1);
        assert_eq!(removed_1[0].raw, fb12);
        assert!(!cache.by_view.contains_key(&1));
        assert_eq!(cache.by_view.get(&2).map(rune_alloc::SmallBuf::len), Some(1));
        assert_eq!(cache.get(&k23).map(|fb| fb.raw), Some(fb23));

        let removed_3 = cache.remove_view(3);
        assert_eq!(removed_3.len(), 1);
        assert_eq!(removed_3[0].raw, fb23);
        assert!(cache.entries.is_empty());
        assert!(cache.by_view.is_empty());
    }

    #[test]
    fn framebuffer_cache_lru_evicts_at_cap_and_defers_unsubmitted_cb() {
        let mut cache = FramebufferCacheState::default();
        let mut held_1 = None;
        for i in 0..MAX_CACHED_FRAMEBUFFERS {
            let id = (i as u64) + 1;
            let key = make_key(1, 128, 128, 1, &[id]);
            let fb = vk::Framebuffer::from_raw(1_000 + id);
            let InsertOutcome::Inserted { inner, evicted } =
                cache.insert_or_get(key, fb, MAX_CACHED_FRAMEBUFFERS)
            else {
                panic!("expected insert at {i}");
            };
            assert!(evicted.is_none());
            if i == 1 {
                // Keep a strong handle simulating an unsubmitted command buffer.
                held_1 = Some(inner);
            } else if i == 2 {
                // Mark entry 2 used at serial 17 and drop the CB handle (already submitted).
                inner.mark_used(17);
            }
        }
        assert_eq!(cache.entries.len(), MAX_CACHED_FRAMEBUFFERS);

        // Touch entry 0 so entry 1 becomes least recently used.
        assert!(cache.get(&make_key(1, 128, 128, 1, &[1])).is_some());

        // Inserting the 65th entry evicts entry 1 (view_id 2), keeping entry 0 resident.
        let overflow_1 = make_key(1, 128, 128, 1, &[10_000]);
        let InsertOutcome::Inserted { evicted, .. } = cache.insert_or_get(
            overflow_1,
            vk::Framebuffer::from_raw(9_001),
            MAX_CACHED_FRAMEBUFFERS,
        ) else {
            panic!("expected insert for overflow 1");
        };
        let evicted_1 = evicted.expect("65th insert must evict LRU entry 1");
        assert_eq!(evicted_1.raw, vk::Framebuffer::from_raw(1_002));
        assert_eq!(cache.entries.len(), MAX_CACHED_FRAMEBUFFERS);
        assert!(!cache.by_view.contains_key(&2));
        assert!(cache.get(&make_key(1, 128, 128, 1, &[1])).is_some());

        // Eviction cannot destroy entry 1 while the unsubmitted CB still holds its Arc.
        assert!(Arc::into_inner(evicted_1).is_none());
        let held_1 = held_1.expect("held handle for entry 1");
        held_1.mark_used(42);
        let retired_1 = Arc::into_inner(held_1).expect("last CB drop must release entry 1");
        assert_eq!(retired_1.raw, vk::Framebuffer::from_raw(1_002));
        assert_eq!(retired_1.last_used_serial(), 42);

        // Next overflow evicts entry 2 (view_id 3), whose CB already dropped, so it retires now.
        let overflow_2 = make_key(1, 128, 128, 1, &[10_001]);
        let InsertOutcome::Inserted { evicted, .. } = cache.insert_or_get(
            overflow_2,
            vk::Framebuffer::from_raw(9_002),
            MAX_CACHED_FRAMEBUFFERS,
        ) else {
            panic!("expected insert for overflow 2");
        };
        let retired_2 = Arc::into_inner(evicted.expect("66th insert must evict entry 2"))
            .expect("unreferenced evicted entry must retire immediately");
        assert_eq!(retired_2.raw, vk::Framebuffer::from_raw(1_003));
        assert_eq!(retired_2.last_used_serial(), 17);
    }

    #[test]
    fn framebuffer_cache_monotonic_view_ids_do_not_alias_and_drain_clears() {
        let id_a = VulkanTextureViewInner::next_view_id();
        let id_b = VulkanTextureViewInner::next_view_id();
        let id_c = VulkanTextureViewInner::next_view_id();
        assert!(id_a > 0 && id_a < id_b && id_b < id_c);

        let mut cache = FramebufferCacheState::default();
        let fb_a = vk::Framebuffer::from_raw(300);
        assert!(matches!(
            cache.insert_or_get(make_key(1, 32, 32, 1, &[id_a]), fb_a, 8),
            InsertOutcome::Inserted { .. }
        ));
        assert!(cache.get(&make_key(1, 32, 32, 1, &[id_b])).is_none());
        assert_eq!(cache.remove_view(id_a).len(), 1);
        assert!(cache.get(&make_key(1, 32, 32, 1, &[id_b])).is_none());

        let fb_b = vk::Framebuffer::from_raw(301);
        let fb_c = vk::Framebuffer::from_raw(302);
        assert!(matches!(
            cache.insert_or_get(make_key(1, 32, 32, 1, &[id_b]), fb_b, 8),
            InsertOutcome::Inserted { .. }
        ));
        assert!(matches!(
            cache.insert_or_get(make_key(1, 32, 32, 1, &[id_c]), fb_c, 8),
            InsertOutcome::Inserted { .. }
        ));
        let drained = cache.drain_all();
        assert_eq!(drained.len(), 2);
        assert!(drained.contains(&fb_b) && drained.contains(&fb_c));
        assert!(cache.entries.is_empty());
        assert!(cache.by_view.is_empty());
    }
}
