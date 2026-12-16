//! Objective-C wrappers for [`MTLRenderPipelineDescriptor`],
//! [`MTLRenderPipelineColorAttachmentDescriptor`], and
//! [`MTLComputePipelineDescriptor`].

use crate::cf::CFArray;
use crate::macros::opt_ptr;
use crate::msg_send;
use crate::retained::Retained;
use crate::runtime::{NSUInteger, objc_bool};

use super::enums::{
    MTLBlendFactor, MTLBlendOperation, MTLColorWriteMask, MTLPrimitiveTopologyClass,
};
use super::formats::MTLPixelFormat;
use super::objects::{
    MTLComputePipelineDescriptor, MTLFunction, MTLRenderPipelineColorAttachmentDescriptor,
    MTLRenderPipelineColorAttachmentDescriptorArray, MTLRenderPipelineDescriptor,
    MTLVertexDescriptor,
};

impl MTLRenderPipelineDescriptor {
    /// Sets the vertex shader function.
    #[inline]
    pub fn set_vertex_function(&self, function: Option<&MTLFunction>) {
        // SAFETY: `self` and optional `function` are valid.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setVertexFunction: opt_ptr(function)];
        }
    }

    /// Sets the fragment shader function.
    #[inline]
    pub fn set_fragment_function(&self, function: Option<&MTLFunction>) {
        // SAFETY: `self` and optional `function` are valid.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setFragmentFunction: opt_ptr(function)];
        }
    }

    /// Sets the vertex descriptor.
    #[inline]
    pub fn set_vertex_descriptor(&self, descriptor: Option<&MTLVertexDescriptor>) {
        // SAFETY: `self` and optional `descriptor` are valid.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setVertexDescriptor: opt_ptr(descriptor)];
        }
    }

    /// Sets `rasterSampleCount`.
    #[inline]
    pub fn set_raster_sample_count(&self, count: NSUInteger) {
        // SAFETY: `self` is valid.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setRasterSampleCount: count];
        }
    }

    /// Sets `alphaToCoverageEnabled`.
    #[inline]
    pub fn set_alpha_to_coverage_enabled(&self, enabled: bool) {
        // SAFETY: `self` is valid.
        unsafe {
            let (): () =
                msg_send![self.as_objc_ptr(), setAlphaToCoverageEnabled: objc_bool(enabled)];
        }
    }

    /// Returns the retained color attachment descriptor array.
    #[inline]
    pub fn color_attachments(&self) -> Retained<MTLRenderPipelineColorAttachmentDescriptorArray> {
        // SAFETY: `self` is valid.
        let raw: *mut MTLRenderPipelineColorAttachmentDescriptorArray =
            unsafe { msg_send![self.as_objc_ptr(), colorAttachments] };
        // SAFETY: Retains the non-null attachment array.
        unsafe { Retained::retain_raw(raw) }
            .expect("MTLRenderPipelineDescriptor.colorAttachments returned NULL")
    }

    /// Sets `depthAttachmentPixelFormat`.
    #[inline]
    pub fn set_depth_attachment_pixel_format(&self, format: MTLPixelFormat) {
        // SAFETY: `self` is valid.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setDepthAttachmentPixelFormat: format];
        }
    }

    /// Sets `stencilAttachmentPixelFormat`.
    #[inline]
    pub fn set_stencil_attachment_pixel_format(&self, format: MTLPixelFormat) {
        // SAFETY: `self` is valid.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setStencilAttachmentPixelFormat: format];
        }
    }

    /// Sets `inputPrimitiveTopology`.
    #[inline]
    pub fn set_input_primitive_topology(&self, topology: MTLPrimitiveTopologyClass) {
        // SAFETY: `self` is valid.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setInputPrimitiveTopology: topology];
        }
    }

    /// Sets `binaryArchives` (`NSArray<id<MTLBinaryArchive>> *`, bridged as `CFArray`).
    ///
    /// # Safety
    ///
    /// Every element of `archives` must be a valid `id<MTLBinaryArchive>`.
    #[inline]
    pub unsafe fn set_binary_archives(&self, archives: Option<&CFArray>) {
        // SAFETY: `self` is valid; caller guarantees `archives` element types.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setBinaryArchives: opt_ptr(archives)];
        }
    }
}

impl MTLRenderPipelineColorAttachmentDescriptor {
    /// Sets `pixelFormat`.
    #[inline]
    pub fn set_pixel_format(&self, format: MTLPixelFormat) {
        // SAFETY: `self` is valid.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setPixelFormat: format];
        }
    }

    /// Sets `blendingEnabled`.
    #[inline]
    pub fn set_blending_enabled(&self, enabled: bool) {
        // SAFETY: `self` is valid.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setBlendingEnabled: objc_bool(enabled)];
        }
    }

    /// Sets `sourceRGBBlendFactor`.
    #[inline]
    pub fn set_source_rgb_blend_factor(&self, factor: MTLBlendFactor) {
        // SAFETY: `self` is valid.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setSourceRGBBlendFactor: factor];
        }
    }

    /// Sets `destinationRGBBlendFactor`.
    #[inline]
    pub fn set_destination_rgb_blend_factor(&self, factor: MTLBlendFactor) {
        // SAFETY: `self` is valid.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setDestinationRGBBlendFactor: factor];
        }
    }

    /// Sets `rgbBlendOperation`.
    #[inline]
    pub fn set_rgb_blend_operation(&self, op: MTLBlendOperation) {
        // SAFETY: `self` is valid.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setRgbBlendOperation: op];
        }
    }

    /// Sets `sourceAlphaBlendFactor`.
    #[inline]
    pub fn set_source_alpha_blend_factor(&self, factor: MTLBlendFactor) {
        // SAFETY: `self` is valid.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setSourceAlphaBlendFactor: factor];
        }
    }

    /// Sets `destinationAlphaBlendFactor`.
    #[inline]
    pub fn set_destination_alpha_blend_factor(&self, factor: MTLBlendFactor) {
        // SAFETY: `self` is valid.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setDestinationAlphaBlendFactor: factor];
        }
    }

    /// Sets `alphaBlendOperation`.
    #[inline]
    pub fn set_alpha_blend_operation(&self, op: MTLBlendOperation) {
        // SAFETY: `self` is valid.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setAlphaBlendOperation: op];
        }
    }

    /// Sets `writeMask`.
    #[inline]
    pub fn set_write_mask(&self, mask: MTLColorWriteMask) {
        // SAFETY: `self` is valid.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setWriteMask: mask];
        }
    }
}

impl MTLComputePipelineDescriptor {
    /// Sets the compute shader function.
    #[inline]
    pub fn set_compute_function(&self, function: Option<&MTLFunction>) {
        // SAFETY: `self` and optional `function` are valid.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setComputeFunction: opt_ptr(function)];
        }
    }

    /// Sets `binaryArchives` (`NSArray<id<MTLBinaryArchive>> *`, bridged as `CFArray`).
    ///
    /// # Safety
    ///
    /// Every element of `archives` must be a valid `id<MTLBinaryArchive>`.
    #[inline]
    pub unsafe fn set_binary_archives(&self, archives: Option<&CFArray>) {
        // SAFETY: `self` is valid; caller guarantees `archives` element types.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setBinaryArchives: opt_ptr(archives)];
        }
    }
}
