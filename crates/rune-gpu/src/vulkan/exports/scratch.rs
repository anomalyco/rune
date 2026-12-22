//! Pooled per-encoder slot fusing the mutex-guarded `VulkanCommandEncoder` and `active_pass` flag
//! into a single allocation for `vulkan::exports`.

use core::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use crate::vulkan::command::VulkanCommandEncoder;
use crate::vulkan::lock_unpoison;

/// Maximum number of idle [`ExportsEncoderSlot`] allocations retained per `exports::Device`.
pub(super) const EXPORTS_SCRATCH_POOL_CAP: usize = 8;

/// Fused shared encoder cell and active-pass guard pooled per `exports::Device`.
#[derive(Default)]
pub(crate) struct ExportsEncoderSlot {
    pub(crate) enc: Mutex<Option<VulkanCommandEncoder>>,
    pub(crate) active_pass: AtomicBool,
}

impl ExportsEncoderSlot {
    #[inline]
    fn new(raw: Option<VulkanCommandEncoder>) -> Self {
        Self {
            enc: Mutex::new(raw),
            active_pass: AtomicBool::new(false),
        }
    }
}

/// Bounded LIFO pool of exclusively owned [`ExportsEncoderSlot`] allocations (strict leaf lock).
#[derive(Default)]
pub(super) struct ExportsScratchPool {
    items: Mutex<Vec<Arc<ExportsEncoderSlot>>>,
    pub(super) mipmap_cache: crate::mipmap::DeviceMipmapCache,
}

impl ExportsScratchPool {
    /// Returns a pooled slot populated with `raw`, or allocates a fresh `Arc` on miss.
    #[inline]
    pub(super) fn acquire(&self, raw: Option<VulkanCommandEncoder>) -> Arc<ExportsEncoderSlot> {
        if let Some(mut slot) = lock_unpoison(&self.items).pop() {
            if let Some(inner) = Arc::get_mut(&mut slot) {
                *inner.enc.get_mut().unwrap_or_else(|e| e.into_inner()) = raw;
                inner.enc.clear_poison();
                inner.active_pass.store(false, Ordering::Release);
            } else {
                *lock_unpoison(&slot.enc) = raw;
                slot.active_pass.store(false, Ordering::Release);
            }
            return slot;
        }
        Arc::new(ExportsEncoderSlot::new(raw))
    }

    /// Extracts the inner encoder (lock-free when exclusively owned) and immediately releases
    /// `slot` back to the pool if no extra `Arc` remains.
    pub(super) fn take_and_release(
        &self,
        mut slot: Arc<ExportsEncoderSlot>,
    ) -> Option<VulkanCommandEncoder> {
        let enc = if let Some(inner) = Arc::get_mut(&mut slot) {
            let taken = inner
                .enc
                .get_mut()
                .unwrap_or_else(|e| e.into_inner())
                .take();
            inner.enc.clear_poison();
            taken
        } else {
            lock_unpoison(&slot.enc).take()
        };
        self.release(slot);
        enc
    }

    /// Reclaims `slot` only when exclusively owned (skipping pooling while a `forget_lifetime()`
    /// pass still holds an extra `Arc`), dropping any remaining `VulkanCommandEncoder` and any
    /// pool-cap overflow strictly outside `self.items` mutex.
    pub(super) fn release(&self, mut slot: Arc<ExportsEncoderSlot>) {
        let Some(inner) = Arc::get_mut(&mut slot) else {
            return;
        };
        let leftover = inner
            .enc
            .get_mut()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        inner.enc.clear_poison();
        inner.active_pass.store(false, Ordering::Release);
        drop(leftover);
        let overflow = {
            let mut items = lock_unpoison(&self.items);
            if items.len() < EXPORTS_SCRATCH_POOL_CAP {
                items.push(slot);
                None
            } else {
                Some(slot)
            }
        };
        drop(overflow);
    }

    /// Drains idle pooled slots and marks `mipmap_cache` destroyed strictly outside every mutex.
    ///
    /// Called only from `Device::destroy()` (and unit tests).
    pub(super) fn clear(&self) {
        let drained = core::mem::take(&mut *lock_unpoison(&self.items));
        drop(drained);
        self.mipmap_cache.destroy();
    }

    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        lock_unpoison(&self.items).len()
    }
}

impl super::Device {
    #[cfg_attr(feature = "test-gpu-noop", allow(dead_code))]
    #[inline]
    pub(crate) fn mipmap_cache(&self) -> &crate::mipmap::DeviceMipmapCache {
        &self.1.mipmap_cache
    }
}

#[cfg(test)]
mod tests {
    use core::sync::atomic::Ordering;
    use std::sync::Arc;

    use crate::error_hub::ErrorHub;

    use super::super::command::CommandEncoder;
    use super::{EXPORTS_SCRATCH_POOL_CAP, ExportsScratchPool};

    #[test]
    fn exports_scratch_pool_reuses_on_finish_and_drop_skips_shared_and_caps_at_eight() {
        let pool = Arc::new(ExportsScratchPool::default());
        let hub = ErrorHub::new();

        let enc1 = CommandEncoder::new(1, None, Arc::clone(&pool), Arc::clone(&hub));
        let ptr1 = Arc::as_ptr(enc1.slot()).addr();
        let cb1 = enc1.finish();
        assert!(cb1.raw.is_none());
        assert_eq!(pool.len(), 1);

        let enc2 = CommandEncoder::new(2, None, Arc::clone(&pool), Arc::clone(&hub));
        assert_eq!(Arc::as_ptr(enc2.slot()).addr(), ptr1);
        assert!(!enc2.slot().active_pass.load(Ordering::Acquire));
        assert_eq!(pool.len(), 0);
        drop(enc2);
        assert_eq!(pool.len(), 1);

        let enc3 = CommandEncoder::new(3, None, Arc::clone(&pool), Arc::clone(&hub));
        assert_eq!(Arc::as_ptr(enc3.slot()).addr(), ptr1);
        let extra_finish = Arc::clone(enc3.slot());
        let cb3 = enc3.finish();
        assert!(cb3.raw.is_none());
        assert_eq!(pool.len(), 0);
        drop(extra_finish);
        assert_eq!(pool.len(), 0);

        let enc4 = CommandEncoder::new(4, None, Arc::clone(&pool), Arc::clone(&hub));
        enc4.slot().active_pass.store(true, Ordering::Release);
        let extra_drop = Arc::clone(enc4.slot());
        drop(enc4);
        assert_eq!(pool.len(), 0);
        assert!(extra_drop.active_pass.load(Ordering::Acquire));
        drop(extra_drop);

        let mut held = Vec::new();
        for _ in 0..(EXPORTS_SCRATCH_POOL_CAP + 4) {
            held.push(pool.acquire(None));
        }
        assert_eq!(pool.len(), 0);
        for slot in held {
            pool.release(slot);
        }
        assert_eq!(pool.len(), EXPORTS_SCRATCH_POOL_CAP);

        pool.clear();
        assert_eq!(pool.len(), 0);
    }
}
