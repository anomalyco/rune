//! Pure-Rust bounded LIFO recycler for idle Vulkan command pools.
//!
//! Kept free of `rune-vk-ffi` types so retention, overflow, locking, and trim behavior compile and
//! unit-test on every host target without a Vulkan loader.

#![forbid(unsafe_code)]
#![cfg_attr(not(any(target_os = "linux", target_os = "android")), allow(dead_code))]

use std::sync::{Mutex, MutexGuard};

/// Maximum idle `VkCommandPool` instances retained per logical device (matches DX12's
/// `ALLOCATOR_POOL_CAP`).
///
/// Pools are created lazily, so a single-surface app only retains as many pools as it actually
/// keeps in flight concurrently. Multi-surface workloads and batched submissions avoid repeated
/// `vkCreateCommandPool`/`vkDestroyCommandPool` churn up to this cap, while `sync/trim.rs`
/// reclaims idle pools down to 1 on soft trim and 0 on idle rest.
pub(crate) const MAX_IDLE_COMMAND_POOLS: usize = 16;

/// Bounded LIFO recycler that runs `create`, `reset`, and `destroy` callbacks strictly outside its
/// leaf mutex.
pub(crate) struct PoolRecycler<T> {
    cap: usize,
    pools: Mutex<Vec<T>>,
}

impl<T> Default for PoolRecycler<T> {
    fn default() -> Self {
        Self::new(MAX_IDLE_COMMAND_POOLS)
    }
}

impl<T> PoolRecycler<T> {
    #[must_use]
    pub(crate) const fn new(cap: usize) -> Self {
        Self { cap, pools: Mutex::new(Vec::new()) }
    }

    #[inline]
    fn lock(&self) -> MutexGuard<'_, Vec<T>> {
        self.pools.lock().unwrap_or_else(|err| err.into_inner())
    }

    /// Pops an idle pool if available, otherwise creates one outside the mutex.
    pub(crate) fn acquire_with<E>(&self, create: impl FnOnce() -> Result<T, E>) -> Result<T, E> {
        let cached = self.lock().pop();
        if let Some(pool) = cached {
            return Ok(pool);
        }
        create()
    }

    /// Returns a completed pool to the idle list, or destroys it outside the mutex if already at
    /// capacity.
    ///
    /// Skips `reset` when the recycler is already full so overflow pools do not pay for a wasted
    /// `vkResetCommandPool` or `PoolTrimState` pool recreation before being destroyed.
    pub(crate) fn recycle_with(
        &self,
        mut pool: T,
        reset: impl FnOnce(&mut T),
        destroy: impl FnOnce(T),
    ) {
        if self.lock().len() >= self.cap {
            destroy(pool);
            return;
        }
        reset(&mut pool);
        let overflow = {
            let mut guard = self.lock();
            if guard.len() < self.cap {
                guard.push(pool);
                None
            } else {
                Some(pool)
            }
        };
        if let Some(excess) = overflow {
            destroy(excess);
        }
    }

    /// Removes and returns all idle pools beyond `keep` so the caller can destroy them outside the
    /// mutex.
    pub(crate) fn take_excess(&self, keep: usize) -> Vec<T> {
        let mut guard = self.lock();
        if guard.len() <= keep {
            Vec::new()
        } else if keep == 0 {
            core::mem::take(&mut *guard)
        } else {
            guard.split_off(keep)
        }
    }

    #[cfg(test)]
    pub(crate) fn push_for_test(&self, pool: T) {
        self.lock().push(pool);
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.lock().len()
    }
}

#[cfg(test)]
#[path = "pool_tests.rs"]
mod pool_tests;
