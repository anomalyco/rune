//! Objective-C wrappers for Metal render, compute, and blit pass descriptors.

use crate::macros::opt_ptr;
use crate::msg_send;
use crate::retained::Retained;
use crate::runtime::NSUInteger;

use super::enums::{MTLLoadAction, MTLStoreAction};
use super::objects::{
    MTLBlitPassDescriptor, MTLBlitPassSampleBufferAttachmentDescriptor,
    MTLBlitPassSampleBufferAttachmentDescriptorArray, MTLBuffer, MTLComputePassDescriptor,
    MTLComputePassSampleBufferAttachmentDescriptor,
    MTLComputePassSampleBufferAttachmentDescriptorArray, MTLCounterSampleBuffer,
    MTLRenderPassAttachmentDescriptor, MTLRenderPassColorAttachmentDescriptor,
    MTLRenderPassColorAttachmentDescriptorArray, MTLRenderPassDepthAttachmentDescriptor,
    MTLRenderPassDescriptor, MTLRenderPassSampleBufferAttachmentDescriptor,
    MTLRenderPassSampleBufferAttachmentDescriptorArray, MTLRenderPassStencilAttachmentDescriptor,
    MTLTexture,
};
use super::types::MTLClearColor;

impl MTLRenderPassDescriptor {
    /// Returns the retained color attachment descriptor array.
    #[inline]
    pub fn color_attachments(&self) -> Retained<MTLRenderPassColorAttachmentDescriptorArray> {
        // SAFETY: `self` is valid.
        let raw: *mut MTLRenderPassColorAttachmentDescriptorArray =
            unsafe { msg_send![self.as_objc_ptr(), colorAttachments] };
        // SAFETY: Retains the non-null array.
        unsafe { Retained::retain_raw(raw) }
            .expect("MTLRenderPassDescriptor.colorAttachments returned NULL")
    }

    /// Returns the retained depth attachment descriptor.
    #[inline]
    pub fn depth_attachment(&self) -> Retained<MTLRenderPassDepthAttachmentDescriptor> {
        // SAFETY: `self` is valid.
        let raw: *mut MTLRenderPassDepthAttachmentDescriptor =
            unsafe { msg_send![self.as_objc_ptr(), depthAttachment] };
        // SAFETY: Retains the non-null descriptor.
        unsafe { Retained::retain_raw(raw) }
            .expect("MTLRenderPassDescriptor.depthAttachment returned NULL")
    }

    /// Returns the retained stencil attachment descriptor.
    #[inline]
    pub fn stencil_attachment(&self) -> Retained<MTLRenderPassStencilAttachmentDescriptor> {
        // SAFETY: `self` is valid.
        let raw: *mut MTLRenderPassStencilAttachmentDescriptor =
            unsafe { msg_send![self.as_objc_ptr(), stencilAttachment] };
        // SAFETY: Retains the non-null descriptor.
        unsafe { Retained::retain_raw(raw) }
            .expect("MTLRenderPassDescriptor.stencilAttachment returned NULL")
    }

    /// Sets `visibilityResultBuffer`.
    #[inline]
    pub fn set_visibility_result_buffer(&self, buffer: Option<&MTLBuffer>) {
        // SAFETY: `self` and optional `buffer` are valid.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setVisibilityResultBuffer: opt_ptr(buffer)];
        }
    }

    /// Returns the retained sample buffer attachment descriptor array.
    #[inline]
    pub fn sample_buffer_attachments(
        &self,
    ) -> Retained<MTLRenderPassSampleBufferAttachmentDescriptorArray> {
        // SAFETY: `self` is valid.
        let raw: *mut MTLRenderPassSampleBufferAttachmentDescriptorArray =
            unsafe { msg_send![self.as_objc_ptr(), sampleBufferAttachments] };
        // SAFETY: Retains the non-null array.
        unsafe { Retained::retain_raw(raw) }
            .expect("MTLRenderPassDescriptor.sampleBufferAttachments returned NULL")
    }
}

impl MTLRenderPassAttachmentDescriptor {
    /// Sets `texture`.
    #[inline]
    pub fn set_texture(&self, texture: Option<&MTLTexture>) {
        // SAFETY: `self` and optional `texture` are valid.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setTexture: opt_ptr(texture)];
        }
    }

    /// Sets mipmap `level`.
    #[inline]
    pub fn set_level(&self, level: NSUInteger) {
        // SAFETY: `self` is valid.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setLevel: level];
        }
    }

    /// Sets array/cube `slice`.
    #[inline]
    pub fn set_slice(&self, slice: NSUInteger) {
        // SAFETY: `self` is valid.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setSlice: slice];
        }
    }

    /// Sets 3D texture `depthPlane`.
    #[inline]
    pub fn set_depth_plane(&self, depth_plane: NSUInteger) {
        // SAFETY: `self` is valid.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setDepthPlane: depth_plane];
        }
    }

    /// Sets `resolveTexture`.
    #[inline]
    pub fn set_resolve_texture(&self, texture: Option<&MTLTexture>) {
        // SAFETY: `self` and optional `texture` are valid.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setResolveTexture: opt_ptr(texture)];
        }
    }

    /// Sets `loadAction`.
    #[inline]
    pub fn set_load_action(&self, action: MTLLoadAction) {
        // SAFETY: `self` is valid.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setLoadAction: action];
        }
    }

    /// Sets `storeAction`.
    #[inline]
    pub fn set_store_action(&self, action: MTLStoreAction) {
        // SAFETY: `self` is valid.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setStoreAction: action];
        }
    }
}

impl MTLRenderPassColorAttachmentDescriptor {
    /// Sets `clearColor`.
    #[inline]
    pub fn set_clear_color(&self, color: MTLClearColor) {
        // SAFETY: `self` is valid.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setClearColor: color];
        }
    }
}

impl MTLRenderPassDepthAttachmentDescriptor {
    /// Sets `clearDepth`.
    #[inline]
    pub fn set_clear_depth(&self, depth: f64) {
        // SAFETY: `self` is valid.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setClearDepth: depth];
        }
    }
}

impl MTLRenderPassStencilAttachmentDescriptor {
    /// Sets `clearStencil`.
    #[inline]
    pub fn set_clear_stencil(&self, stencil: u32) {
        // SAFETY: `self` is valid.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setClearStencil: stencil];
        }
    }
}

impl MTLRenderPassSampleBufferAttachmentDescriptor {
    /// Sets `sampleBuffer`.
    #[inline]
    pub fn set_sample_buffer(&self, buffer: Option<&MTLCounterSampleBuffer>) {
        // SAFETY: `self` and optional `buffer` are valid.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setSampleBuffer: opt_ptr(buffer)];
        }
    }

    /// Sets `startOfVertexSampleIndex`.
    ///
    /// # Safety
    ///
    /// `index` must be a valid sample index in the attached
    /// [`MTLCounterSampleBuffer`] (less than its `sample_count`) when the pass
    /// is encoded, or [`MTLCounterDontSample`](super::MTLCounterDontSample).
    #[inline]
    pub unsafe fn set_start_of_vertex_sample_index(&self, index: NSUInteger) {
        // SAFETY: `self` is valid; caller guarantees `index` is in bounds or `MTLCounterDontSample`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setStartOfVertexSampleIndex: index];
        }
    }

    /// Sets `endOfVertexSampleIndex`.
    ///
    /// # Safety
    ///
    /// `index` must be a valid sample index in the attached
    /// [`MTLCounterSampleBuffer`] (less than its `sample_count`) when the pass
    /// is encoded, or [`MTLCounterDontSample`](super::MTLCounterDontSample).
    #[inline]
    pub unsafe fn set_end_of_vertex_sample_index(&self, index: NSUInteger) {
        // SAFETY: `self` is valid; caller guarantees `index` is in bounds or `MTLCounterDontSample`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setEndOfVertexSampleIndex: index];
        }
    }

    /// Sets `startOfFragmentSampleIndex`.
    ///
    /// # Safety
    ///
    /// `index` must be a valid sample index in the attached
    /// [`MTLCounterSampleBuffer`] (less than its `sample_count`) when the pass
    /// is encoded, or [`MTLCounterDontSample`](super::MTLCounterDontSample).
    #[inline]
    pub unsafe fn set_start_of_fragment_sample_index(&self, index: NSUInteger) {
        // SAFETY: `self` is valid; caller guarantees `index` is in bounds or `MTLCounterDontSample`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setStartOfFragmentSampleIndex: index];
        }
    }

    /// Sets `endOfFragmentSampleIndex`.
    ///
    /// # Safety
    ///
    /// `index` must be a valid sample index in the attached
    /// [`MTLCounterSampleBuffer`] (less than its `sample_count`) when the pass
    /// is encoded, or [`MTLCounterDontSample`](super::MTLCounterDontSample).
    #[inline]
    pub unsafe fn set_end_of_fragment_sample_index(&self, index: NSUInteger) {
        // SAFETY: `self` is valid; caller guarantees `index` is in bounds or `MTLCounterDontSample`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setEndOfFragmentSampleIndex: index];
        }
    }
}

impl MTLComputePassDescriptor {
    /// Returns the retained sample buffer attachment descriptor array.
    #[inline]
    pub fn sample_buffer_attachments(
        &self,
    ) -> Retained<MTLComputePassSampleBufferAttachmentDescriptorArray> {
        // SAFETY: `self` is valid.
        let raw: *mut MTLComputePassSampleBufferAttachmentDescriptorArray =
            unsafe { msg_send![self.as_objc_ptr(), sampleBufferAttachments] };
        // SAFETY: Retains the non-null array.
        unsafe { Retained::retain_raw(raw) }
            .expect("MTLComputePassDescriptor.sampleBufferAttachments returned NULL")
    }
}

impl MTLBlitPassDescriptor {
    /// Returns the retained sample buffer attachment descriptor array.
    #[inline]
    pub fn sample_buffer_attachments(
        &self,
    ) -> Retained<MTLBlitPassSampleBufferAttachmentDescriptorArray> {
        // SAFETY: `self` is valid.
        let raw: *mut MTLBlitPassSampleBufferAttachmentDescriptorArray =
            unsafe { msg_send![self.as_objc_ptr(), sampleBufferAttachments] };
        // SAFETY: Retains the non-null array.
        unsafe { Retained::retain_raw(raw) }
            .expect("MTLBlitPassDescriptor.sampleBufferAttachments returned NULL")
    }
}

macro_rules! impl_encoder_sample_attachment {
    ($($ty:ident),+ $(,)?) => {
        $(
            impl $ty {
                /// Sets `sampleBuffer`.
                #[inline]
                pub fn set_sample_buffer(&self, buffer: Option<&MTLCounterSampleBuffer>) {
                    // SAFETY: `self` and optional `buffer` are valid.
                    unsafe {
                        let (): () =
                            msg_send![self.as_objc_ptr(), setSampleBuffer: opt_ptr(buffer)];
                    }
                }

                /// Sets `startOfEncoderSampleIndex`.
                ///
                /// # Safety
                ///
                /// `index` must be a valid sample index in the attached
                /// [`MTLCounterSampleBuffer`] (less than its `sample_count`) when the pass
                /// is encoded, or [`MTLCounterDontSample`](super::MTLCounterDontSample).
                #[inline]
                pub unsafe fn set_start_of_encoder_sample_index(&self, index: NSUInteger) {
                    // SAFETY: `self` is valid; caller guarantees `index` is in bounds or `MTLCounterDontSample`.
                    unsafe {
                        let (): () =
                            msg_send![self.as_objc_ptr(), setStartOfEncoderSampleIndex: index];
                    }
                }

                /// Sets `endOfEncoderSampleIndex`.
                ///
                /// # Safety
                ///
                /// `index` must be a valid sample index in the attached
                /// [`MTLCounterSampleBuffer`] (less than its `sample_count`) when the pass
                /// is encoded, or [`MTLCounterDontSample`](super::MTLCounterDontSample).
                #[inline]
                pub unsafe fn set_end_of_encoder_sample_index(&self, index: NSUInteger) {
                    // SAFETY: `self` is valid; caller guarantees `index` is in bounds or `MTLCounterDontSample`.
                    unsafe {
                        let (): () =
                            msg_send![self.as_objc_ptr(), setEndOfEncoderSampleIndex: index];
                    }
                }
            }
        )+
    };
}

impl_encoder_sample_attachment!(
    MTLComputePassSampleBufferAttachmentDescriptor,
    MTLBlitPassSampleBufferAttachmentDescriptor,
);
