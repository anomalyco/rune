//! Bounded, LRU-evicting per-device `VkFramebuffer` cache keyed by monotonic texture-view IDs.
//!
//! Entries hold `Arc<VulkanFramebufferInner>` without `Arc<VulkanDeviceShared>`, preserving the
//! cycle-free retirement invariant (P1-4). Recorded command encoders and unsubmitted command
//! buffers hold [`VulkanFramebuffer`] wrappers (which carry `Arc<VulkanDeviceShared>` alongside a
//! strong reference to `VulkanFramebufferInner`) so LRU eviction cannot retire a framebuffer that
//! is still waiting to be submitted.
//!
//! Lock ordering: `FramebufferCache::state` -> `VulkanSync::state` (and never held across
//! `vkCreateFramebuffer`, `vkDestroyFramebuffer`, `VulkanSync::fb_destroy_lock`, `submit_lock`,
//! or `queue_lock`). Enqueuing into `VulkanSync::retired_framebuffers` while still holding
//! `FramebufferCache::state` ensures a concurrent final `VulkanTextureViewInner::drop` cannot
//! enqueue or destroy its `VkImageView` before a removed framebuffer is registered for retirement.

use core::sync::atomic::{AtomicU64, Ordering};
use std::collections::hash_map::Entry;
use std::sync::{Arc, Mutex};

use rune_alloc::{SmallBuf, SmallVec};
use rune_core::FxHashMap;

use crate::vulkan::device::VulkanDeviceShared;
use crate::vulkan::query::validate::INLINE_PASS_ATTACHMENTS;
use crate::vulkan::sync::VulkanSync;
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
        if self.last_used_serial.load(Ordering::Relaxed) < serial {
            self.last_used_serial.fetch_max(serial, Ordering::AcqRel);
        }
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
            if let Some(serial) =
                enqueue_if_last(&self.shared.sync, inner, || self.shared.is_hardware_lost())
            {
                self.shared.sync.flush_framebuffers(&self.shared, Some(serial));
            }
        }
    }
}

#[inline]
fn enqueue_if_last(
    sync: &VulkanSync,
    fb: Arc<VulkanFramebufferInner>,
    is_lost: impl FnOnce() -> bool,
) -> Option<u64> {
    let inner = Arc::into_inner(fb)?;
    let used = inner.last_used_serial();
    sync.enqueue_framebuffer_retire(used, inner.raw, is_lost).then_some(used)
}

struct CachedFramebuffer {
    inner: Arc<VulkanFramebufferInner>,
    access_tick: u64,
}

enum InsertOutcome {
    Inserted { inner: Arc<VulkanFramebufferInner>, evicted: Option<Arc<VulkanFramebufferInner>> },
    Duplicate { existing: Arc<VulkanFramebufferInner>, unused: vk::Framebuffer },
}

enum InsertResult {
    Inserted { inner: Arc<VulkanFramebufferInner>, flush_serial: Option<u64> },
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

        match self.insert_and_enqueue(
            &shared.sync,
            key,
            created,
            MAX_CACHED_FRAMEBUFFERS,
            || shared.is_hardware_lost(),
        ) {
            InsertResult::Inserted { inner, flush_serial } => {
                if let Some(serial) = flush_serial {
                    shared.sync.flush_framebuffers(shared, Some(serial));
                }
                Ok(VulkanFramebuffer::new(shared, inner))
            }
            InsertResult::Duplicate { existing, unused } => {
                // SAFETY: `unused` was never inserted or returned, so no command buffer references it.
                unsafe { shared.raw.destroy_framebuffer(unused) };
                Ok(VulkanFramebuffer::new(shared, existing))
            }
        }
    }

    fn insert_and_enqueue(
        &self,
        sync: &VulkanSync,
        key: FramebufferKey,
        created: vk::Framebuffer,
        capacity: usize,
        is_lost: impl FnOnce() -> bool,
    ) -> InsertResult {
        let mut state = lock_unpoison(&self.state);
        match state.insert_or_get(key, created, capacity) {
            InsertOutcome::Inserted { inner, evicted } => {
                let flush_serial = evicted.and_then(|fb| enqueue_if_last(sync, fb, is_lost));
                InsertResult::Inserted { inner, flush_serial }
            }
            InsertOutcome::Duplicate { existing, unused } => {
                InsertResult::Duplicate { existing, unused }
            }
        }
    }

    /// Removes every cached framebuffer referencing `view_id`, enqueuing any unreferenced handle
    /// into `VulkanSync` before releasing the cache lock, then flushes ready entries outside it.
    pub(crate) fn remove_view(&self, shared: &VulkanDeviceShared, view_id: u64) {
        if let Some(serial) =
            self.remove_view_and_enqueue(&shared.sync, view_id, || shared.is_hardware_lost())
        {
            shared.sync.flush_framebuffers(shared, Some(serial));
        }
    }

    fn remove_view_and_enqueue(
        &self,
        sync: &VulkanSync,
        view_id: u64,
        is_lost: impl Fn() -> bool,
    ) -> Option<u64> {
        let mut state = lock_unpoison(&self.state);
        let removed = state.remove_view(view_id);
        let mut max_ready: Option<u64> = None;
        for fb in removed {
            if let Some(serial) = enqueue_if_last(sync, fb, &is_lost) {
                max_ready = Some(max_ready.map_or(serial, |prev| prev.max(serial)));
            }
        }
        max_ready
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
    use core::time::Duration;
    use std::sync::mpsc::{self, RecvTimeoutError};
    use std::sync::{Arc, Condvar, Mutex};
    use std::thread;

    use rune_alloc::SmallVec;

    use super::{
        FramebufferCache, FramebufferCacheState, FramebufferKey, InsertOutcome, InsertResult,
        MAX_CACHED_FRAMEBUFFERS, VulkanFramebuffer, enqueue_if_last,
    };
    use crate::vulkan::descriptors::VulkanTextureViewInner;
    use crate::vulkan::sync::VulkanSync;
    use crate::vulkan::vk_ffi as vk;

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum DestroyEvent {
        Fb(vk::Framebuffer),
        View(vk::ImageView),
    }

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

    #[test]
    fn eviction_paused_before_flush_destroys_fb_before_view_once() {
        let cache = FramebufferCache::new();
        let sync = VulkanSync::new_fence_ring();
        let (v1, v2) = (11, 22);
        let fb_a = vk::Framebuffer::from_raw(501);
        let fb_b = vk::Framebuffer::from_raw(502);
        let iv1 = vk::ImageView::from_raw(601);
        let log = Mutex::new(Vec::new());

        // Populate entry for `v1` and drop the caller Arc so `strong_count == 1`.
        assert!(matches!(
            cache.insert_and_enqueue(&sync, make_key(1, 64, 64, 1, &[v1]), fb_a, 1, || false),
            InsertResult::Inserted { flush_serial: None, .. }
        ));

        // Step A: evict `fb_a` and pause BEFORE calling `flush_framebuffers_with`.
        let InsertResult::Inserted { flush_serial: Some(0), .. } =
            cache.insert_and_enqueue(&sync, make_key(1, 64, 64, 1, &[v2]), fb_b, 1, || false)
        else {
            panic!("evicting unused fb_a must report immediate flush at serial 0");
        };

        // Step B: final drop of `v1` sees `v1` already removed from `by_view`, then retires `iv1`.
        assert_eq!(cache.remove_view_and_enqueue(&sync, v1, || false), None);
        sync.retire_image_view_at_with(
            0,
            iv1,
            || false,
            |fb| log.lock().unwrap().push(DestroyEvent::Fb(fb)),
            |iv| log.lock().unwrap().push(DestroyEvent::View(iv)),
        );
        assert_eq!(*log.lock().unwrap(), vec![DestroyEvent::Fb(fb_a), DestroyEvent::View(iv1)]);

        // Step A resumes: flushing must be a no-op (zero double-destroy).
        sync.flush_framebuffers_with(
            Some(0),
            || false,
            |fb| log.lock().unwrap().push(DestroyEvent::Fb(fb)),
        );
        assert_eq!(*log.lock().unwrap(), vec![DestroyEvent::Fb(fb_a), DestroyEvent::View(iv1)]);
    }

    #[test]
    fn in_flight_eviction_and_unsubmitted_cb_drain_fb_before_view() {
        let cache = FramebufferCache::new();
        let sync = VulkanSync::new_fence_ring();
        let fb_a = vk::Framebuffer::from_raw(701);
        let fb_b = vk::Framebuffer::from_raw(702);
        let iv1 = vk::ImageView::from_raw(801);
        let log = Mutex::new(Vec::new());

        // Evict while an unsubmitted CB still holds `cb_fb` (`strong_count == 2`).
        let InsertResult::Inserted { inner: cb_fb, flush_serial: None } =
            cache.insert_and_enqueue(&sync, make_key(1, 64, 64, 1, &[1]), fb_a, 1, || false)
        else {
            panic!("expected fresh insert");
        };
        assert!(matches!(
            cache.insert_and_enqueue(&sync, make_key(1, 64, 64, 1, &[2]), fb_b, 1, || false),
            InsertResult::Inserted { flush_serial: None, .. }
        ));

        // CB submits at serial 10, drops `cb_fb` before `v1`, and neither destroys early.
        cb_fb.mark_used(10);
        assert_eq!(enqueue_if_last(&sync, cb_fb, || false), None);
        assert_eq!(cache.remove_view_and_enqueue(&sync, 1, || false), None);
        sync.retire_image_view_at_with(
            10,
            iv1,
            || false,
            |fb| log.lock().unwrap().push(DestroyEvent::Fb(fb)),
            |iv| log.lock().unwrap().push(DestroyEvent::View(iv)),
        );
        sync.drain_completed_for_test(
            9,
            |fb| log.lock().unwrap().push(DestroyEvent::Fb(fb)),
            |iv| log.lock().unwrap().push(DestroyEvent::View(iv)),
        );
        assert!(log.lock().unwrap().is_empty());

        sync.drain_completed_for_test(
            10,
            |fb| log.lock().unwrap().push(DestroyEvent::Fb(fb)),
            |iv| log.lock().unwrap().push(DestroyEvent::View(iv)),
        );
        assert_eq!(*log.lock().unwrap(), vec![DestroyEvent::Fb(fb_a), DestroyEvent::View(iv1)]);
    }

    #[test]
    fn concurrent_view_retire_waits_for_mid_flight_fb_destroy() {
        struct ReleaseOnDrop<'a>(&'a (Mutex<bool>, Condvar));
        impl Drop for ReleaseOnDrop<'_> {
            fn drop(&mut self) {
                let (lock, cv) = self.0;
                *lock.lock().unwrap_or_else(|e| e.into_inner()) = true;
                cv.notify_all();
            }
        }

        let cache = FramebufferCache::new();
        let sync = VulkanSync::new_fence_ring();
        let fb_a = vk::Framebuffer::from_raw(901);
        let fb_b = vk::Framebuffer::from_raw(902);
        let iv1 = vk::ImageView::from_raw(903);
        let log = Mutex::new(Vec::new());
        let release_fb = (Mutex::new(false), Condvar::new());

        assert!(matches!(
            cache.insert_and_enqueue(&sync, make_key(1, 32, 32, 1, &[1]), fb_a, 1, || false),
            InsertResult::Inserted { flush_serial: None, .. }
        ));
        assert!(matches!(
            cache.insert_and_enqueue(&sync, make_key(1, 32, 32, 1, &[2]), fb_b, 1, || false),
            InsertResult::Inserted { flush_serial: Some(0), .. }
        ));

        let (entered_fb_tx, entered_fb_rx) = mpsc::channel();
        let (entered_b_tx, entered_b_rx) = mpsc::channel();
        let (done_tx, done_rx) = mpsc::channel();
        let (sync_ref, cache_ref, log_ref, release_ref) = (&sync, &cache, &log, &release_fb);

        let (fb_entered, removed_by_b, b_wait_res) = thread::scope(|s| {
            // Unconditionally wakes thread A even if an unwind occurs before the explicit drop.
            let release_guard = ReleaseOnDrop(release_ref);
            s.spawn(move || {
                sync_ref.flush_framebuffers_with(Some(0), || false, |fb| {
                    entered_fb_tx.send(()).ok();
                    let (lock, cv) = release_ref;
                    let mut released = lock.lock().unwrap_or_else(|e| e.into_inner());
                    while !*released {
                        released = cv.wait(released).unwrap_or_else(|e| e.into_inner());
                    }
                    log_ref.lock().unwrap_or_else(|e| e.into_inner()).push(DestroyEvent::Fb(fb));
                });
            });
            let fb_entered = entered_fb_rx.recv().is_ok();

            s.spawn(move || {
                let removed = cache_ref.remove_view_and_enqueue(sync_ref, 1, || false);
                entered_b_tx.send(removed).ok();
                sync_ref.retire_image_view_at_with(
                    0,
                    iv1,
                    || false,
                    |fb| log_ref.lock().unwrap_or_else(|e| e.into_inner()).push(DestroyEvent::Fb(fb)),
                    |iv| log_ref.lock().unwrap_or_else(|e| e.into_inner()).push(DestroyEvent::View(iv)),
                );
                done_tx.send(()).ok();
            });
            let removed_by_b = entered_b_rx.recv().ok();
            let b_wait_res = done_rx.recv_timeout(Duration::from_millis(50));
            drop(release_guard);
            (fb_entered, removed_by_b, b_wait_res)
        });

        assert!(fb_entered, "thread A must enter destroy_framebuffer");
        assert_eq!(removed_by_b, Some(None), "thread B must see v1 already removed by eviction");
        assert!(
            matches!(b_wait_res, Err(RecvTimeoutError::Timeout)),
            "view destroy must wait for mid-flight fb destroy, got {b_wait_res:?}"
        );
        assert!(done_rx.try_recv().is_ok(), "thread B must finish once thread A completes");
        assert_eq!(*log.lock().unwrap(), vec![DestroyEvent::Fb(fb_a), DestroyEvent::View(iv1)]);
    }
}
