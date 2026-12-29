//! Live `VulkanDevice` / `VulkanQueue` handle tracking and teardown callback draining.
//!
//! `RetainedObject`'s raw-handle variants never hold `Arc<VulkanDeviceShared>`, but
//! `RetainedObject::Callback` can hold (or trigger) user closures that capture a `Buffer`,
//! `Texture`, `Device`, or `Queue`. Tracking live `VulkanDevice` and `VulkanQueue` handles
//! separately from resource `Arc<VulkanDeviceShared>` references lets teardown wait for in-flight
//! work and drain queued callbacks outside internal mutexes when the last handle drops without an
//! explicit `device.poll(...)`, breaking the reference cycle so `vkDestroyDevice` runs cleanly.

use core::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use super::super::device::{VulkanDevice, VulkanDeviceShared};
use super::super::lock_unpoison;
use super::super::surface::wait_graphics_queue_idle;
use super::{RetainedObject, RetainedResources, VulkanSync, release_retained};

/// Counts of live user-facing `VulkanDevice` and `VulkanQueue` handles on a `VulkanDeviceShared`.
pub(super) struct HandleCounts {
    devices: AtomicUsize,
    queues: AtomicUsize,
}

impl HandleCounts {
    #[must_use]
    pub(super) const fn new() -> Self {
        Self { devices: AtomicUsize::new(0), queues: AtomicUsize::new(0) }
    }

    #[inline]
    pub(super) fn inc_device(&self) {
        self.devices.fetch_add(1, Ordering::Relaxed);
    }

    #[inline]
    #[must_use]
    pub(super) fn dec_device(&self) -> bool {
        self.devices.fetch_sub(1, Ordering::AcqRel) == 1
    }

    #[inline]
    pub(super) fn inc_queue(&self) {
        self.queues.fetch_add(1, Ordering::Relaxed);
    }

    #[inline]
    #[must_use]
    pub(super) fn dec_queue(&self) -> bool {
        self.queues.fetch_sub(1, Ordering::AcqRel) == 1
    }

    #[inline]
    #[must_use]
    pub(super) fn has_devices(&self) -> bool {
        self.devices.load(Ordering::Acquire) > 0
    }

    #[inline]
    #[must_use]
    pub(super) fn has_queues(&self) -> bool {
        self.queues.load(Ordering::Acquire) > 0
    }
}

impl VulkanDevice {
    pub(crate) fn from_shared(shared: Arc<VulkanDeviceShared>) -> Self {
        shared.sync.handles.inc_device();
        Self { shared }
    }
}

impl Clone for VulkanDevice {
    fn clone(&self) -> Self {
        self.shared.sync.handles.inc_device();
        Self { shared: Arc::clone(&self.shared) }
    }
}

impl Drop for VulkanDevice {
    fn drop(&mut self) {
        if self.shared.sync.handles.dec_device() {
            self.shared.sync.drain_pending_callbacks(&self.shared);
        }
    }
}

impl RetainedResources {
    #[must_use]
    pub(super) fn has_callbacks(&self) -> bool {
        self.entries
            .iter()
            .any(|(_, batch)| batch.iter().any(|obj| matches!(obj, RetainedObject::Callback(_))))
            || self.deferred.iter().any(|obj| matches!(obj, RetainedObject::Callback(_)))
    }
}

impl VulkanSync {
    #[inline]
    #[must_use]
    pub(crate) fn has_live_devices(&self) -> bool {
        self.handles.has_devices()
    }

    /// Waits for in-flight GPU work and drains queued `RetainedObject::Callback` entries strictly
    /// outside internal mutexes so re-entrant `Buffer`/`Device` calls or drops cannot deadlock.
    #[cold]
    #[inline(never)]
    pub(crate) fn drain_pending_callbacks(&self, shared: &VulkanDeviceShared) {
        let has_cbs = lock_unpoison(&self.state).retained.has_callbacks();
        if !has_cbs {
            return;
        }
        if shared.is_hardware_lost() {
            self.drain_hardware_lost(shared);
            return;
        }
        if !wait_graphics_queue_idle(shared) {
            // Non-device-loss idle wait failure: leave retained objects (including external
            // texture release callbacks) queued rather than running them while GPU work may still
            // be executing, matching `VulkanSync::shutdown`.
            return;
        }
        if shared.is_hardware_lost() {
            self.drain_hardware_lost(shared);
            return;
        }
        let _ = self.poll_completed(shared);
        // Only drain leftover uncompleted/deferred callbacks once no `VulkanQueue` remains to
        // submit concurrent work after `wait_graphics_queue_idle` returned.
        if !self.handles.has_queues() {
            let remaining = lock_unpoison(&self.state)
                .retained
                .take_matching(|obj| matches!(obj, RetainedObject::Callback(_)));
            if !remaining.is_empty() {
                release_retained(shared, remaining);
            }
        }
    }
}
