//! Objective-C wrappers for [`MTLComputeCommandEncoder`].

use core::ffi::c_void;

use crate::macros::opt_ptr;
use crate::msg_send;
use crate::runtime::{NSUInteger, objc_bool};

use super::objects::{
    MTLBuffer, MTLComputeCommandEncoder, MTLComputePipelineState, MTLCounterSampleBuffer,
    MTLSamplerState, MTLTexture,
};
use super::enums::MTLResourceUsage;
use super::types::MTLSize;

impl MTLComputeCommandEncoder {
    /// Sets the active compute pipeline state.
    #[inline]
    pub fn set_compute_pipeline_state(&self, state: &MTLComputePipelineState) {
        // SAFETY: `self` and `state` are valid.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setComputePipelineState: state.as_ptr()];
        }
    }

    /// Copies up to 4 KiB of inline constant data into slot `index`.
    ///
    /// # Safety
    ///
    /// `bytes` must be valid for reading `length` bytes, and `index` must be in bounds.
    #[inline]
    pub unsafe fn set_bytes(&self, bytes: *const c_void, length: NSUInteger, index: NSUInteger) {
        // SAFETY: `self` is valid; caller guarantees `bytes` and `index`.
        unsafe {
            let (): () =
                msg_send![self.as_objc_ptr(), setBytes: bytes, length: length, atIndex: index];
        }
    }

    /// Binds a buffer at `index` with byte `offset`.
    ///
    /// # Safety
    ///
    /// `offset` and `index` must satisfy Metal validation rules.
    #[inline]
    pub unsafe fn set_buffer(
        &self,
        buffer: Option<&MTLBuffer>,
        offset: NSUInteger,
        index: NSUInteger,
    ) {
        // SAFETY: `self` is valid; caller guarantees `offset` and `index`.
        unsafe {
            let (): () = msg_send![
                self.as_objc_ptr(),
                setBuffer: opt_ptr(buffer),
                offset: offset,
                atIndex: index,
            ];
        }
    }

    /// Binds a texture at `index`.
    ///
    /// # Safety
    ///
    /// `index` must be in bounds.
    #[inline]
    pub unsafe fn set_texture(&self, texture: Option<&MTLTexture>, index: NSUInteger) {
        // SAFETY: `self` is valid; caller guarantees `index`.
        unsafe {
            let (): () =
                msg_send![self.as_objc_ptr(), setTexture: opt_ptr(texture), atIndex: index];
        }
    }

    /// Declares that `texture` is accessed through an argument buffer during compute dispatches.
    ///
    /// # Safety
    ///
    /// `texture` must belong to the same `MTLDevice` and remain alive until the command buffer
    /// completes.
    #[inline]
    pub unsafe fn use_texture_resource(&self, texture: &MTLTexture, usage: MTLResourceUsage) {
        // SAFETY: `self` and `texture` are valid; caller keeps `texture` alive through completion.
        unsafe {
            let (): () = msg_send![
                self.as_objc_ptr(),
                useResource: texture.as_objc_ptr(),
                usage: usage,
            ];
        }
    }

    /// Binds a sampler state at `index`.
    ///
    /// # Safety
    ///
    /// `index` must be in bounds.
    #[inline]
    pub unsafe fn set_sampler_state(&self, sampler: Option<&MTLSamplerState>, index: NSUInteger) {
        // SAFETY: `self` is valid; caller guarantees `index`.
        unsafe {
            let (): () =
                msg_send![self.as_objc_ptr(), setSamplerState: opt_ptr(sampler), atIndex: index];
        }
    }

    /// Sets the threadgroup memory allocation size in bytes at `index`.
    ///
    /// # Safety
    ///
    /// `length` must be 16-byte aligned and within device limits; `index` must be in bounds.
    #[inline]
    pub unsafe fn set_threadgroup_memory_length(&self, length: NSUInteger, index: NSUInteger) {
        // SAFETY: `self` is valid; caller guarantees `length` and `index`.
        unsafe {
            let (): () =
                msg_send![self.as_objc_ptr(), setThreadgroupMemoryLength: length, atIndex: index];
        }
    }

    /// Dispatches a grid of threadgroups.
    ///
    /// # Safety
    ///
    /// A compute pipeline state and all bound resources must be valid for the
    /// dispatch, `threadgroups_per_grid` and `threads_per_threadgroup` must have
    /// non-zero dimensions within device and pipeline limits, and encoding must
    /// still be active.
    #[inline]
    pub unsafe fn dispatch_threadgroups(
        &self,
        threadgroups_per_grid: MTLSize,
        threads_per_threadgroup: MTLSize,
    ) {
        // SAFETY: `self` is valid; caller guarantees bound pipeline/resources, valid grid sizes, and active encoding.
        unsafe {
            let (): () = msg_send![
                self.as_objc_ptr(),
                dispatchThreadgroups: threadgroups_per_grid,
                threadsPerThreadgroup: threads_per_threadgroup,
            ];
        }
    }

    /// Dispatches a grid of threadgroups whose counts come from `indirect_buffer`.
    ///
    /// # Safety
    ///
    /// `indirect_buffer` must hold valid dispatch arguments at `indirect_buffer_offset`.
    #[inline]
    pub unsafe fn dispatch_threadgroups_indirect(
        &self,
        indirect_buffer: &MTLBuffer,
        indirect_buffer_offset: NSUInteger,
        threads_per_threadgroup: MTLSize,
    ) {
        // SAFETY: Caller guarantees valid bound state and indirect buffer range.
        unsafe {
            let (): () = msg_send![
                self.as_objc_ptr(),
                dispatchThreadgroupsWithIndirectBuffer: indirect_buffer.as_ptr(),
                indirectBufferOffset: indirect_buffer_offset,
                threadsPerThreadgroup: threads_per_threadgroup,
            ];
        }
    }

    /// Records a counter sample into `sample_buffer` at `sample_index`.
    ///
    /// # Safety
    ///
    /// `sample_index` must be in bounds of `sample_buffer`.
    #[inline]
    pub unsafe fn sample_counters_in_buffer(
        &self,
        sample_buffer: &MTLCounterSampleBuffer,
        sample_index: NSUInteger,
        barrier: bool,
    ) {
        // SAFETY: `self` and `sample_buffer` are valid; caller guarantees `sample_index`.
        unsafe {
            let (): () = msg_send![
                self.as_objc_ptr(),
                sampleCountersInBuffer: sample_buffer.as_ptr(),
                atSampleIndex: sample_index,
                withBarrier: objc_bool(barrier),
            ];
        }
    }
}
