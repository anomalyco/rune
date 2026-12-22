//! Bounded per-device LIFO pool of fused [`ExportsEncoderSlot`] allocations for `dx12::exports`.

#![forbid(unsafe_code)]

use core::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use super::super::command::Dx12CommandEncoder;

pub(super) const EXPORTS_SCRATCH_POOL_CAP: usize = 8;

/// Shared per-encoder mutex and active-pass guard, pooled per [`super::Device`].
#[derive(Default)]
pub(crate) struct ExportsEncoderSlot {
    pub(super) enc: Mutex<Option<Dx12CommandEncoder>>,
    pub(super) active_pass: AtomicBool,
}

#[cfg(test)]
impl ExportsEncoderSlot {
    pub(crate) fn try_lock(
        &self,
    ) -> std::sync::TryLockResult<std::sync::MutexGuard<'_, Option<Dx12CommandEncoder>>> {
        self.enc.try_lock()
    }
}

/// Bounded LIFO pool of exclusively owned [`ExportsEncoderSlot`] allocations (strict leaf lock).
#[derive(Default)]
pub(super) struct ExportsScratchPool {
    items: Mutex<Vec<Arc<ExportsEncoderSlot>>>,
    pub(super) mipmap_cache: crate::mipmap::DeviceMipmapCache,
}

impl ExportsScratchPool {
    #[inline]
    pub(super) fn acquire(&self, raw: Option<Dx12CommandEncoder>) -> Arc<ExportsEncoderSlot> {
        let pooled = self.items.lock().unwrap_or_else(|e| e.into_inner()).pop();
        let mut slot = pooled.unwrap_or_default();
        if let Some(enc) = raw {
            let inner =
                Arc::get_mut(&mut slot).expect("pooled ExportsEncoderSlot is exclusively owned");
            *inner.enc.get_mut().unwrap_or_else(|e| e.into_inner()) = Some(enc);
        }
        slot
    }

    /// Drops any retained [`Dx12CommandEncoder`] strictly outside every mutex, then returns
    /// `slot` to the pool only when exclusively owned (no live `forget_lifetime()` pass).
    pub(super) fn release(&self, mut slot: Arc<ExportsEncoderSlot>) {
        let Some(inner) = Arc::get_mut(&mut slot) else {
            return;
        };
        inner.active_pass.store(false, Ordering::Release);
        let leftover = inner.enc.get_mut().unwrap_or_else(|e| e.into_inner()).take();
        inner.enc.clear_poison();
        drop(leftover);
        let overflow = {
            let mut items = self.items.lock().unwrap_or_else(|e| e.into_inner());
            if items.len() < EXPORTS_SCRATCH_POOL_CAP {
                items.push(slot);
                None
            } else {
                Some(slot)
            }
        };
        drop(overflow);
    }

    /// Called only from `Device::destroy()` (and unit tests); marks `mipmap_cache` destroyed.
    pub(super) fn clear(&self) {
        let drained = {
            let mut items = self.items.lock().unwrap_or_else(|e| e.into_inner());
            core::mem::take(&mut *items)
        };
        drop(drained);
        self.mipmap_cache.destroy();
    }

    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.items.lock().unwrap_or_else(|e| e.into_inner()).len()
    }
}

#[cfg(test)]
mod tests {
    use core::sync::atomic::Ordering;
    use std::sync::Arc;

    use crate::types::{
        Color, DeviceDescriptor, Error, ErrorFilter, Extent3d, InstanceDescriptor, LoadOp,
        Operations, RequestAdapterOptions, StoreOp, TextureDimension, TextureFormat, TextureUsages,
        TextureViewDescriptor,
    };

    use super::super::{self as exports, CommandEncoderDescriptor};
    use super::{EXPORTS_SCRATCH_POOL_CAP, ExportsScratchPool};

    fn open_warp_device() -> Option<(exports::Device, exports::Queue)> {
        let instance = exports::Instance::new(InstanceDescriptor::new_without_display_handle());
        let adapter = rune_core::task::block_on(instance.request_adapter(&RequestAdapterOptions {
            force_fallback_adapter: true,
            ..Default::default()
        }))
        .ok()?;
        rune_core::task::block_on(adapter.request_device(&DeviceDescriptor::default())).ok()
    }

    #[test]
    fn pool_reuses_exclusive_slot_skips_shared_caps_at_eight_and_clears() {
        let pool = ExportsScratchPool::default();
        assert_eq!(pool.len(), 0);

        // Exclusive release resets active_pass and returns the same Arc allocation on next acquire.
        let s1 = pool.acquire(None);
        s1.active_pass.store(true, Ordering::Release);
        let ptr1 = Arc::as_ptr(&s1);
        pool.release(s1);
        assert_eq!(pool.len(), 1);

        let s2 = pool.acquire(None);
        assert!(core::ptr::eq(ptr1, Arc::as_ptr(&s2)), "expected pooled slot reuse");
        assert!(!s2.active_pass.load(Ordering::Acquire), "reused slot must clear active_pass");
        assert_eq!(pool.len(), 0);

        // Extra Arc clone (e.g. forgotten pass) skips pooling without mutating shared state.
        let held = Arc::clone(&s2);
        s2.active_pass.store(true, Ordering::Release);
        pool.release(s2);
        assert_eq!(pool.len(), 0, "shared slot must not be returned to pool");
        assert!(held.active_pass.load(Ordering::Acquire));
        drop(held);

        // Pool evicts overflow beyond EXPORTS_SCRATCH_POOL_CAP and clear() drains everything.
        let slots: Vec<_> = (0..EXPORTS_SCRATCH_POOL_CAP + 4).map(|_| pool.acquire(None)).collect();
        for slot in slots {
            pool.release(slot);
        }
        assert_eq!(pool.len(), EXPORTS_SCRATCH_POOL_CAP);
        pool.clear();
        assert_eq!(pool.len(), 0);
    }

    #[test]
    fn dx12_exports_pool_reuses_across_pass_skips_forgotten_and_clears_on_destroy() {
        let Some((device, _queue)) = open_warp_device() else {
            return;
        };

        let target = device.create_texture(&exports::TextureDescriptor {
            label: Some("scratch_pool_rt"),
            size: Extent3d { width: 4, height: 4, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: TextureDimension::D2,
            format: TextureFormat::Rgba8Unorm,
            usage: TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        });
        let view = target.create_view(&TextureViewDescriptor::default());

        // 1. Reuse slot across create -> begin_render_pass -> drop(pass) -> finish().
        let mut enc1 = device.create_command_encoder(&CommandEncoderDescriptor::default());
        let ptr1 = Arc::as_ptr(enc1.slot_for_test());
        {
            let pass = enc1.begin_render_pass(&exports::RenderPassDescriptor {
                label: Some("scratch_pass_1"),
                color_attachments: &[Some(exports::RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: Operations { load: LoadOp::Clear(Color::BLACK), store: StoreOp::Store },
                })],
                ..Default::default()
            });
            drop(pass);
        }
        let _cb1 = enc1.finish();
        assert_eq!(device.1.len(), 1);

        let enc2 = device.create_command_encoder(&CommandEncoderDescriptor::default());
        assert!(core::ptr::eq(ptr1, Arc::as_ptr(enc2.slot_for_test())));
        assert_eq!(device.1.len(), 0);
        // Dropping an unfinished encoder also returns its slot to the pool.
        drop(enc2);
        assert_eq!(device.1.len(), 1);

        // 2. A forgotten RenderPass outliving the encoder keeps the slot out of the pool.
        let mut enc3 = device.create_command_encoder(&CommandEncoderDescriptor::default());
        assert!(core::ptr::eq(ptr1, Arc::as_ptr(enc3.slot_for_test())));
        let forgotten = enc3
            .begin_render_pass(&exports::RenderPassDescriptor {
                label: Some("scratch_pass_forgotten"),
                color_attachments: &[Some(exports::RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: Operations { load: LoadOp::Load, store: StoreOp::Store },
                })],
                ..Default::default()
            })
            .forget_lifetime();
        let scope = device.push_error_scope(ErrorFilter::Validation);
        let _cb3 = enc3.finish();
        assert!(rune_core::task::block_on(scope.pop()).is_some());
        assert_eq!(device.1.len(), 0, "slot with live forgotten pass must not be pooled");
        drop(forgotten);
        assert_eq!(device.1.len(), 0);

        // 3. More than 8 color attachments reports a clean validation error and leaves pass idle.
        let mut enc4 = device.create_command_encoder(&CommandEncoderDescriptor::default());
        let scope = device.push_error_scope(ErrorFilter::Validation);
        let too_many: [Option<exports::RenderPassColorAttachment<'_>>; 9] = [const { None }; 9];
        let bad_pass = enc4.begin_render_pass(&exports::RenderPassDescriptor {
            color_attachments: &too_many,
            ..Default::default()
        });
        drop(bad_pass);
        let err = rune_core::task::block_on(scope.pop());
        assert!(
            matches!(
                &err,
                Some(Error::Validation { description, .. })
                    if description.contains("exceeds 8 color attachments")
            ),
            "expected >8 color attachments validation error, got {err:?}",
        );
        assert!(!enc4.slot_for_test().active_pass.load(Ordering::Acquire));
        drop(enc4);
        assert_eq!(device.1.len(), 1);

        // 4. Cap-8 eviction and Device::destroy() clearing.
        let encoders: Vec<_> = (0..EXPORTS_SCRATCH_POOL_CAP + 2)
            .map(|_| device.create_command_encoder(&CommandEncoderDescriptor::default()))
            .collect();
        drop(encoders);
        assert_eq!(device.1.len(), EXPORTS_SCRATCH_POOL_CAP);
        device.destroy();
        assert_eq!(device.1.len(), 0, "Device::destroy must clear pooled encoder slots");
    }
}
