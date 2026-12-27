//! Objective-C wrappers for [`MTLCommandQueue`], [`MTLCommandBuffer`],
//! [`MTLCommandEncoder`], [`MTLDrawable`], [`MTLEvent`], and [`MTLSharedEvent`].

use crate::cf::CFTimeInterval;
use crate::msg_send;
use crate::retained::Retained;
use crate::runtime::{AnyObject, BOOL, NSUInteger, from_objc_bool};

use super::enums::MTLCommandBufferStatus;
use super::objects::{
    MTLBlitCommandEncoder, MTLBlitPassDescriptor, MTLCommandBuffer, MTLCommandEncoder,
    MTLCommandQueue, MTLComputeCommandEncoder, MTLComputePassDescriptor, MTLDevice, MTLDrawable,
    MTLEvent, MTLRenderCommandEncoder, MTLRenderPassDescriptor, MTLSharedEvent,
};
use super::types::{MTLCommandBufferHandler, MTLDrawablePresentedHandler};

impl MTLCommandQueue {
    /// Creates and retains a command buffer that keeps strong references to encoded resources.
    #[inline]
    pub fn command_buffer(&self) -> Option<Retained<MTLCommandBuffer>> {
        // SAFETY: `self` is a valid `MTLCommandQueue`; returns an autoreleased buffer.
        let raw: *mut MTLCommandBuffer = unsafe { msg_send![self.as_objc_ptr(), commandBuffer] };
        // SAFETY: Retains `raw` if non-null.
        unsafe { Retained::retain_raw(raw) }
    }

    /// Creates and retains a command buffer with unretained resource references.
    ///
    /// # Safety
    ///
    /// Callers must keep every resource encoded into the returned command buffer
    /// alive until the GPU finishes executing it.
    #[inline]
    pub unsafe fn command_buffer_with_unretained_references(
        &self,
    ) -> Option<Retained<MTLCommandBuffer>> {
        // SAFETY: `self` is a valid `MTLCommandQueue`; caller upholds resource lifetimes.
        let raw: *mut MTLCommandBuffer =
            unsafe { msg_send![self.as_objc_ptr(), commandBufferWithUnretainedReferences] };
        // SAFETY: Retains `raw` if non-null.
        unsafe { Retained::retain_raw(raw) }
    }
}

impl MTLCommandBuffer {
    /// Begins a render command encoder configured by `descriptor`.
    ///
    /// # Safety
    ///
    /// - `self` must not yet have been committed via [`Self::commit`].
    /// - No other command encoder may currently be active on `self`.
    /// - `descriptor` must satisfy Metal's render-pass validation rules for
    ///   `self`'s owning device (valid attachment textures, formats, dimensions,
    ///   sample counts, load/store actions, and sample buffer attachments).
    #[inline]
    pub unsafe fn render_command_encoder(
        &self,
        descriptor: &MTLRenderPassDescriptor,
    ) -> Option<Retained<MTLRenderCommandEncoder>> {
        // SAFETY: `self` and `descriptor` are valid; caller guarantees Metal
        // command-buffer state and descriptor preconditions; returns an autoreleased encoder.
        let raw: *mut MTLRenderCommandEncoder = unsafe {
            msg_send![
                self.as_objc_ptr(),
                renderCommandEncoderWithDescriptor: descriptor.as_ptr()
            ]
        };
        // SAFETY: Retains `raw` if non-null.
        unsafe { Retained::retain_raw(raw) }
    }

    /// Begins a default compute command encoder.
    ///
    /// # Safety
    ///
    /// - `self` must not yet have been committed via [`Self::commit`].
    /// - No other command encoder may currently be active on `self`.
    #[inline]
    pub unsafe fn compute_command_encoder(&self) -> Option<Retained<MTLComputeCommandEncoder>> {
        // SAFETY: `self` is valid; caller guarantees Metal command-buffer state;
        // returns an autoreleased encoder.
        let raw: *mut MTLComputeCommandEncoder =
            unsafe { msg_send![self.as_objc_ptr(), computeCommandEncoder] };
        // SAFETY: Retains `raw` if non-null.
        unsafe { Retained::retain_raw(raw) }
    }

    /// Begins a compute command encoder configured by `descriptor`.
    ///
    /// # Safety
    ///
    /// - `self` must not yet have been committed via [`Self::commit`].
    /// - No other command encoder may currently be active on `self`.
    /// - `descriptor` must satisfy Metal's compute-pass validation rules for
    ///   `self`'s owning device.
    #[inline]
    pub unsafe fn compute_command_encoder_with_descriptor(
        &self,
        descriptor: &MTLComputePassDescriptor,
    ) -> Option<Retained<MTLComputeCommandEncoder>> {
        // SAFETY: `self` and `descriptor` are valid; caller guarantees Metal
        // command-buffer state and descriptor preconditions; returns an autoreleased encoder.
        let raw: *mut MTLComputeCommandEncoder = unsafe {
            msg_send![
                self.as_objc_ptr(),
                computeCommandEncoderWithDescriptor: descriptor.as_ptr()
            ]
        };
        // SAFETY: Retains `raw` if non-null.
        unsafe { Retained::retain_raw(raw) }
    }

    /// Begins a default blit command encoder.
    ///
    /// # Safety
    ///
    /// - `self` must not yet have been committed via [`Self::commit`].
    /// - No other command encoder may currently be active on `self`.
    #[inline]
    pub unsafe fn blit_command_encoder(&self) -> Option<Retained<MTLBlitCommandEncoder>> {
        // SAFETY: `self` is valid; caller guarantees Metal command-buffer state;
        // returns an autoreleased encoder.
        let raw: *mut MTLBlitCommandEncoder =
            unsafe { msg_send![self.as_objc_ptr(), blitCommandEncoder] };
        // SAFETY: Retains `raw` if non-null.
        unsafe { Retained::retain_raw(raw) }
    }

    /// Begins a blit command encoder configured by `descriptor`.
    ///
    /// # Safety
    ///
    /// - `self` must not yet have been committed via [`Self::commit`].
    /// - No other command encoder may currently be active on `self`.
    /// - `descriptor` must satisfy Metal's blit-pass validation rules for
    ///   `self`'s owning device.
    #[inline]
    pub unsafe fn blit_command_encoder_with_descriptor(
        &self,
        descriptor: &MTLBlitPassDescriptor,
    ) -> Option<Retained<MTLBlitCommandEncoder>> {
        // SAFETY: `self` and `descriptor` are valid; caller guarantees Metal
        // command-buffer state and descriptor preconditions; returns an autoreleased encoder.
        let raw: *mut MTLBlitCommandEncoder = unsafe {
            msg_send![
                self.as_objc_ptr(),
                blitCommandEncoderWithDescriptor: descriptor.as_ptr()
            ]
        };
        // SAFETY: Retains `raw` if non-null.
        unsafe { Retained::retain_raw(raw) }
    }

    /// Encodes a GPU wait until `event` reaches at least `value`.
    ///
    /// # Safety
    ///
    /// - `self` must not yet have been committed via [`Self::commit`].
    /// - No command encoder may currently be active on `self`.
    /// - `event` must be compatible with `self`'s owning device.
    #[inline]
    pub unsafe fn encode_wait_for_event(&self, event: &MTLEvent, value: u64) {
        // SAFETY: `self` and `event` are valid; caller guarantees Metal command-buffer state.
        unsafe {
            let (): () =
                msg_send![self.as_objc_ptr(), encodeWaitForEvent: event.as_ptr(), value: value];
        }
    }

    /// Encodes a GPU signal setting `event` to `value`.
    ///
    /// # Safety
    ///
    /// - `self` must not yet have been committed via [`Self::commit`].
    /// - No command encoder may currently be active on `self`.
    /// - `event` must be compatible with `self`'s owning device.
    #[inline]
    pub unsafe fn encode_signal_event(&self, event: &MTLEvent, value: u64) {
        // SAFETY: `self` and `event` are valid; caller guarantees Metal command-buffer state.
        unsafe {
            let (): () =
                msg_send![self.as_objc_ptr(), encodeSignalEvent: event.as_ptr(), value: value];
        }
    }

    /// Schedules `drawable` for presentation once this command buffer executes.
    ///
    /// # Safety
    ///
    /// - `self` must not yet have been committed via [`Self::commit`].
    /// - `drawable` must be a valid drawable eligible for presentation.
    #[inline]
    pub unsafe fn present_drawable(&self, drawable: &MTLDrawable) {
        // SAFETY: `self` and `drawable` are valid; caller guarantees Metal command-buffer state.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), presentDrawable: drawable.as_ptr()];
        }
    }

    /// Commits this command buffer for execution.
    ///
    /// # Safety
    ///
    /// - Must be called at most once on `self` (while `self` has not yet been committed).
    /// - Every command encoder created from `self` must have already ended via
    ///   [`MTLCommandEncoder::end_encoding`].
    #[inline]
    pub unsafe fn commit(&self) {
        // SAFETY: `self` is a valid uncommitted `MTLCommandBuffer` with no active encoders.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), commit];
        }
    }

    /// Blocks the calling thread until this command buffer is scheduled.
    ///
    /// # Safety
    ///
    /// - `self` must have already been committed via [`Self::commit`]; waiting
    ///   on an uncommitted command buffer deadlocks the calling thread or
    ///   triggers a Metal validation failure.
    #[inline]
    pub unsafe fn wait_until_scheduled(&self) {
        // SAFETY: `self` is a valid committed `MTLCommandBuffer`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), waitUntilScheduled];
        }
    }

    /// Blocks the calling thread until this command buffer completes execution.
    ///
    /// # Safety
    ///
    /// - `self` must have already been committed via [`Self::commit`]; waiting
    ///   on an uncommitted command buffer deadlocks the calling thread or
    ///   triggers a Metal validation failure.
    #[inline]
    pub unsafe fn wait_until_completed(&self) {
        // SAFETY: `self` is a valid committed `MTLCommandBuffer`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), waitUntilCompleted];
        }
    }

    /// Returns the current execution status.
    #[inline]
    pub fn status(&self) -> MTLCommandBufferStatus {
        // SAFETY: `self` is a valid `MTLCommandBuffer`.
        unsafe { msg_send![self.as_objc_ptr(), status] }
    }

    /// Returns the retained `NSError` if execution failed.
    #[inline]
    pub fn error(&self) -> Option<Retained<AnyObject>> {
        // SAFETY: `self` is a valid `MTLCommandBuffer`.
        let raw: *mut AnyObject = unsafe { msg_send![self.as_objc_ptr(), error] };
        // SAFETY: Retains `raw` if non-null.
        unsafe { Retained::retain_raw(raw) }
    }

    /// Registers a handler invoked when this command buffer is scheduled.
    ///
    /// # Safety
    ///
    /// - Must be called before committing this command buffer.
    /// - `block` must be a valid non-null Objective-C block matching
    ///   `void (^)(id<MTLCommandBuffer>)`.
    /// - Metal invokes the block asynchronously on an arbitrary thread, so all
    ///   captured Rust state must outlive command-buffer scheduling (`'static`
    ///   or externally synchronized) and be thread-safe (`Send` + `Sync` as
    ///   accessed). Copying the block via `_Block_copy` does not make captured
    ///   non-`Send` state or dangling borrows safe across threads.
    #[inline]
    pub unsafe fn add_scheduled_handler(&self, block: MTLCommandBufferHandler) {
        // SAFETY: `self` is valid; caller guarantees `block` ABI, lifetime, and thread safety.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), addScheduledHandler: block];
        }
    }

    /// Registers a handler invoked when this command buffer completes.
    ///
    /// # Safety
    ///
    /// - Must be called before committing this command buffer.
    /// - `block` must be a valid non-null Objective-C block matching
    ///   `void (^)(id<MTLCommandBuffer>)`.
    /// - Metal invokes the block asynchronously on an arbitrary thread, so all
    ///   captured Rust state must outlive command-buffer completion (`'static`
    ///   or externally synchronized) and be thread-safe (`Send` + `Sync` as
    ///   accessed). Copying the block via `_Block_copy` does not make captured
    ///   non-`Send` state or dangling borrows safe across threads.
    #[inline]
    pub unsafe fn add_completed_handler(&self, block: MTLCommandBufferHandler) {
        // SAFETY: `self` is valid; caller guarantees `block` ABI, lifetime, and thread safety.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), addCompletedHandler: block];
        }
    }
}

impl MTLCommandEncoder {
    /// Finishes recording commands into this encoder.
    ///
    /// # Safety
    ///
    /// - Must be called at most once on an active encoder created from an
    ///   uncommitted [`MTLCommandBuffer`]; calling `end_encoding` more than
    ///   once or encoding further commands afterward triggers `SIGSEGV`/`SIGABRT`
    ///   in Metal.
    #[inline]
    pub unsafe fn end_encoding(&self) {
        // SAFETY: `self` is a valid active `MTLCommandEncoder` that has not yet ended.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), endEncoding];
        }
    }
}

impl MTLDrawable {
    /// Presents this drawable as soon as possible.
    #[inline]
    pub fn present(&self) {
        // SAFETY: `self` is a valid `MTLDrawable`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), present];
        }
    }

    /// Presents this drawable at the specified host media time.
    #[inline]
    pub fn present_at_time(&self, presentation_time: CFTimeInterval) {
        // SAFETY: `self` is a valid `MTLDrawable`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), presentAtTime: presentation_time];
        }
    }

    /// Presents this drawable after the previous drawable has been shown for `duration`.
    #[inline]
    pub fn present_after_minimum_duration(&self, duration: CFTimeInterval) {
        // SAFETY: `self` is a valid `MTLDrawable`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), presentAfterMinimumDuration: duration];
        }
    }

    /// Registers a handler invoked once the drawable has been presented on screen.
    ///
    /// # Safety
    ///
    /// - `block` must be a valid non-null Objective-C block matching
    ///   `void (^)(id<MTLDrawable>)`.
    /// - Metal invokes the block asynchronously on an arbitrary thread, so all
    ///   captured Rust state must outlive drawable presentation (`'static` or
    ///   externally synchronized) and be thread-safe (`Send` + `Sync` as
    ///   accessed). Copying the block via `_Block_copy` does not make captured
    ///   non-`Send` state or dangling borrows safe across threads.
    #[inline]
    pub unsafe fn add_presented_handler(&self, block: MTLDrawablePresentedHandler) {
        // SAFETY: `self` is valid; caller guarantees `block` ABI, lifetime, and thread safety.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), addPresentedHandler: block];
        }
    }

    /// Returns the host media time at which this drawable was presented (`0.0` if skipped/pending).
    #[inline]
    pub fn presented_time(&self) -> CFTimeInterval {
        // SAFETY: `self` is a valid `MTLDrawable`.
        unsafe { msg_send![self.as_objc_ptr(), presentedTime] }
    }

    /// Returns the unique drawable identifier.
    #[inline]
    pub fn drawable_id(&self) -> NSUInteger {
        // SAFETY: `self` is a valid `MTLDrawable`.
        unsafe { msg_send![self.as_objc_ptr(), drawableID] }
    }
}

impl MTLEvent {
    /// Returns the retained owning [`MTLDevice`], if any.
    #[inline]
    pub fn device(&self) -> Option<Retained<MTLDevice>> {
        // SAFETY: `self` is a valid `MTLEvent`.
        let raw: *mut MTLDevice = unsafe { msg_send![self.as_objc_ptr(), device] };
        // SAFETY: Retains `raw` if non-null.
        unsafe { Retained::retain_raw(raw) }
    }
}

impl MTLSharedEvent {
    /// Returns the current signaled value.
    #[inline]
    pub fn signaled_value(&self) -> u64 {
        // SAFETY: `self` is a valid `MTLSharedEvent`.
        unsafe { msg_send![self.as_objc_ptr(), signaledValue] }
    }

    /// Signals the event from the CPU with `value`.
    #[inline]
    pub fn set_signaled_value(&self, value: u64) {
        // SAFETY: `self` is a valid `MTLSharedEvent`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setSignaledValue: value];
        }
    }

    /// Waits on the CPU until `signaledValue >= value` or `timeout_ms` elapses.
    ///
    /// Returns `true` if the event reached `value`, or `false` on timeout.
    #[inline]
    pub fn wait_until_signaled_value(&self, value: u64, timeout_ms: u64) -> bool {
        // SAFETY: `self` is a valid `MTLSharedEvent`.
        let v: BOOL = unsafe {
            msg_send![self.as_objc_ptr(), waitUntilSignaledValue: value, timeoutMS: timeout_ms]
        };
        from_objc_bool(v)
    }
}
