//! Raw-pointer (`*mut c_void`) Metal interop for adopting an externally owned `MTLCommandQueue`,
//! borrowing raw `MTLDevice` / `MTLCommandQueue` / `MTLTexture` handles, and importing external
//! `MTLTexture` objects without coupling callers to Rune's internal Objective-C wrapper types.

#![allow(unsafe_code)]

use core::any::Any;
use core::ffi::c_void;
use std::sync::Arc;

use rune_objc::Retained;
use rune_objc::metal::{MTLCommandQueue, MTLTexture};

use crate::types::{Backends, DeviceDescriptor, Label, RequestDeviceError};

use super::super::MetalAdapter;
use super::{Adapter, Device, Instance, Queue, Texture, TextureDescriptor};

impl Instance {
    /// Adopts an externally created `id<MTLCommandQueue>` and its owning `id<MTLDevice>` without
    /// taking exclusive ownership or tearing them down when Rune's handles drop.
    ///
    /// Rune retains (`objc_retain`) an independent `+1` reference to both the queue and its device,
    /// creates its own `MTLSharedEvent` to track only Rune-submitted command buffers, and leaves
    /// the queue's debug label untouched. Pass the returned handles with `self` to
    /// `Gpu::try_from_wgpu` and `App::with_gpu` / `WindowSpec::with_gpu`.
    ///
    /// Returns `Err` if `Backends::METAL` is disabled on this instance, `raw_queue` is null,
    /// `desc` requests unsupported features, or creating Rune's tracking `MTLSharedEvent` fails.
    ///
    /// # Safety
    /// If non-null, `raw_queue` must be a valid, live Objective-C `id<MTLCommandQueue>` pointer
    /// whose `-device` returns a valid `id<MTLDevice>`. While sharing the queue, the caller must
    /// ensure external command buffers and Rune submissions follow Metal's queue-ordering and
    /// resource-hazard rules (for example, ordered commits on the shared queue or explicit
    /// `MTLEvent` waits/signals for untracked resources).
    pub unsafe fn adopt_raw_metal_queue(
        &self,
        raw_queue: *mut c_void,
        desc: &DeviceDescriptor<Label<'_>>,
    ) -> Result<(Adapter, Device, Queue), RequestDeviceError> {
        if !self.backends.contains(Backends::METAL) {
            return Err(RequestDeviceError::from_message(
                "InstanceDescriptor::backends does not include Backends::METAL",
            ));
        }
        // SAFETY: caller guarantees `raw_queue` is null or a live `id<MTLCommandQueue>`.
        let Some(queue) = (unsafe { Retained::retain_raw(raw_queue.cast::<MTLCommandQueue>()) })
        else {
            return Err(RequestDeviceError::from_message(
                "raw Metal command queue pointer is null",
            ));
        };
        super::super::init_direct_hooks();
        let mtl_device = queue.device();
        let adapter = Adapter(Arc::new(MetalAdapter::new(mtl_device.clone())));
        let (dev, q) = super::super::device::new_with_queue(
            mtl_device,
            Some(queue),
            adapter.0.caps,
            adapter.0.features,
            desc,
        )?;
        Ok((
            adapter,
            Device(Arc::new(dev), Arc::default()),
            Queue(Arc::new(q)),
        ))
    }
}

impl Device {
    /// Returns a borrowed, unretained `id<MTLDevice>` pointer (`None` only on the `noop` backend).
    ///
    /// The returned pointer does not increment the Objective-C retain count and remains valid for
    /// at least as long as `self` is alive; retain it before storing it beyond `self`.
    #[inline]
    #[must_use]
    pub fn try_raw_metal_device_ptr(&self) -> Option<*mut c_void> {
        Some(self.0.shared.device.as_ptr().cast::<c_void>())
    }

    /// Imports an externally created `id<MTLTexture>` by retaining an independent `+1` reference.
    ///
    /// If provided, `keep_alive` is retained alongside the `MTLTexture` until the returned
    /// [`Texture`] and every Rune GPU submission referencing it have finished.
    ///
    /// Returns `Err` if `raw_texture` is null or was created on a different `MTLDevice` than
    /// `self`.
    ///
    /// # Safety
    /// If non-null, `raw_texture` must be a valid, live Objective-C `id<MTLTexture>` whose pixel
    /// format, dimensions, mip/layer counts, sample count, and usage are compatible with `desc`.
    /// The caller must keep any non-retained external backing store (such as an `IOSurface` or
    /// `MTLHeap` suballocation) valid until `keep_alive` drops, and must synchronize external
    /// reads/writes against Rune's submissions on the shared queue.
    pub unsafe fn texture_from_raw_metal(
        &self,
        raw_texture: *mut c_void,
        desc: &TextureDescriptor<'_>,
        keep_alive: Option<Arc<dyn Any + Send + Sync>>,
    ) -> Result<Texture, String> {
        // SAFETY: caller guarantees `raw_texture` is null or a live `id<MTLTexture>`.
        let Some(mtl) = (unsafe { Retained::retain_raw(raw_texture.cast::<MTLTexture>()) }) else {
            return Err("raw Metal texture pointer is null".to_owned());
        };
        if mtl.device().as_ptr() != self.0.shared.device.as_ptr() {
            return Err("raw Metal texture belongs to a different MTLDevice".to_owned());
        }
        let owner = keep_alive.unwrap_or_else(|| Arc::new(()));
        Ok(self.texture_from_metal(mtl, desc, owner))
    }
}

impl Queue {
    /// Returns a borrowed, unretained `id<MTLCommandQueue>` pointer (`None` only on the `noop`
    /// backend).
    ///
    /// The returned pointer does not increment the Objective-C retain count and remains valid for
    /// at least as long as `self` is alive; retain it before storing it beyond `self`.
    #[inline]
    #[must_use]
    pub fn try_raw_metal_queue_ptr(&self) -> Option<*mut c_void> {
        Some(self.0.0.queue.as_ptr().cast::<c_void>())
    }
}

impl Texture {
    /// Returns a borrowed, unretained `id<MTLTexture>` pointer, or `None` if this texture is
    /// invalid or backed by the `noop` backend.
    ///
    /// The returned pointer does not increment the Objective-C retain count and remains valid for
    /// at least as long as `self` is alive; retain it before storing it beyond `self`.
    #[inline]
    #[must_use]
    pub fn try_raw_metal_texture_ptr(&self) -> Option<*mut c_void> {
        self.raw.raw.raw.as_ref().map(|t| t.as_ptr().cast::<c_void>())
    }
}
