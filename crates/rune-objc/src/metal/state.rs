//! Objective-C wrappers for depth-stencil, sampler, and vertex descriptors
//! (plus read-only state labels).

use crate::cf::NSString;
use crate::macros::opt_ptr;
use crate::msg_send;
use crate::retained::Retained;
use crate::runtime::{AnyObject, NSUInteger, objc_bool};

use super::enums::{
    MTLCompareFunction, MTLSamplerAddressMode, MTLSamplerBorderColor, MTLSamplerMinMagFilter,
    MTLSamplerMipFilter, MTLStencilOperation, MTLVertexStepFunction,
};
use super::formats::MTLVertexFormat;
use super::objects::{
    MTLComputePipelineState, MTLDepthStencilDescriptor, MTLDepthStencilState,
    MTLRenderPipelineState, MTLSamplerDescriptor, MTLSamplerState, MTLStencilDescriptor,
    MTLVertexAttributeDescriptor, MTLVertexAttributeDescriptorArray,
    MTLVertexBufferLayoutDescriptor, MTLVertexBufferLayoutDescriptorArray, MTLVertexDescriptor,
};

macro_rules! impl_ro_label {
    ($($ty:ident),+ $(,)?) => {
        $(
            impl $ty {
                /// Returns the retained debug label, if set.
                #[inline]
                pub fn label(&self) -> Option<NSString> {
                    // SAFETY: `self` is a valid Metal state object exposing `-label`.
                    let raw: *const AnyObject = unsafe { msg_send![self.as_objc_ptr(), label] };
                    // SAFETY: Retains the toll-free bridged `NSString *` if non-null.
                    unsafe { NSString::retain_ptr(raw) }
                }
            }
        )+
    };
}

impl_ro_label!(
    MTLRenderPipelineState,
    MTLComputePipelineState,
    MTLDepthStencilState,
    MTLSamplerState,
);

impl MTLDepthStencilDescriptor {
    /// Sets `depthCompareFunction`.
    #[inline]
    pub fn set_depth_compare_function(&self, func: MTLCompareFunction) {
        // SAFETY: `self` is valid.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setDepthCompareFunction: func];
        }
    }

    /// Sets `depthWriteEnabled`.
    #[inline]
    pub fn set_depth_write_enabled(&self, enabled: bool) {
        // SAFETY: `self` is valid.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setDepthWriteEnabled: objc_bool(enabled)];
        }
    }

    /// Sets `frontFaceStencil`.
    #[inline]
    pub fn set_front_face_stencil(&self, stencil: Option<&MTLStencilDescriptor>) {
        // SAFETY: `self` and optional `stencil` are valid.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setFrontFaceStencil: opt_ptr(stencil)];
        }
    }

    /// Sets `backFaceStencil`.
    #[inline]
    pub fn set_back_face_stencil(&self, stencil: Option<&MTLStencilDescriptor>) {
        // SAFETY: `self` and optional `stencil` are valid.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setBackFaceStencil: opt_ptr(stencil)];
        }
    }
}

impl MTLStencilDescriptor {
    /// Sets `stencilCompareFunction`.
    #[inline]
    pub fn set_stencil_compare_function(&self, func: MTLCompareFunction) {
        // SAFETY: `self` is valid.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setStencilCompareFunction: func];
        }
    }

    /// Sets `stencilFailureOperation`.
    #[inline]
    pub fn set_stencil_failure_operation(&self, op: MTLStencilOperation) {
        // SAFETY: `self` is valid.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setStencilFailureOperation: op];
        }
    }

    /// Sets `depthFailureOperation`.
    #[inline]
    pub fn set_depth_failure_operation(&self, op: MTLStencilOperation) {
        // SAFETY: `self` is valid.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setDepthFailureOperation: op];
        }
    }

    /// Sets `depthStencilPassOperation`.
    #[inline]
    pub fn set_depth_stencil_pass_operation(&self, op: MTLStencilOperation) {
        // SAFETY: `self` is valid.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setDepthStencilPassOperation: op];
        }
    }

    /// Sets `readMask`.
    #[inline]
    pub fn set_read_mask(&self, mask: u32) {
        // SAFETY: `self` is valid.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setReadMask: mask];
        }
    }

    /// Sets `writeMask`.
    #[inline]
    pub fn set_write_mask(&self, mask: u32) {
        // SAFETY: `self` is valid.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setWriteMask: mask];
        }
    }
}

impl MTLSamplerDescriptor {
    /// Sets `minFilter`.
    #[inline]
    pub fn set_min_filter(&self, filter: MTLSamplerMinMagFilter) {
        // SAFETY: `self` is valid.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setMinFilter: filter];
        }
    }

    /// Sets `magFilter`.
    #[inline]
    pub fn set_mag_filter(&self, filter: MTLSamplerMinMagFilter) {
        // SAFETY: `self` is valid.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setMagFilter: filter];
        }
    }

    /// Sets `mipFilter`.
    #[inline]
    pub fn set_mip_filter(&self, filter: MTLSamplerMipFilter) {
        // SAFETY: `self` is valid.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setMipFilter: filter];
        }
    }

    /// Sets `maxAnisotropy`.
    #[inline]
    pub fn set_max_anisotropy(&self, max_anisotropy: NSUInteger) {
        // SAFETY: `self` is valid.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setMaxAnisotropy: max_anisotropy];
        }
    }

    /// Sets `sAddressMode`.
    #[inline]
    pub fn set_s_address_mode(&self, mode: MTLSamplerAddressMode) {
        // SAFETY: `self` is valid.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setSAddressMode: mode];
        }
    }

    /// Sets `tAddressMode`.
    #[inline]
    pub fn set_t_address_mode(&self, mode: MTLSamplerAddressMode) {
        // SAFETY: `self` is valid.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setTAddressMode: mode];
        }
    }

    /// Sets `rAddressMode`.
    #[inline]
    pub fn set_r_address_mode(&self, mode: MTLSamplerAddressMode) {
        // SAFETY: `self` is valid.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setRAddressMode: mode];
        }
    }

    /// Sets `borderColor`.
    #[inline]
    pub fn set_border_color(&self, color: MTLSamplerBorderColor) {
        // SAFETY: `self` is valid.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setBorderColor: color];
        }
    }

    /// Sets `lodMinClamp`.
    #[inline]
    pub fn set_lod_min_clamp(&self, clamp: f32) {
        // SAFETY: `self` is valid.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setLodMinClamp: clamp];
        }
    }

    /// Sets `lodMaxClamp`.
    #[inline]
    pub fn set_lod_max_clamp(&self, clamp: f32) {
        // SAFETY: `self` is valid.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setLodMaxClamp: clamp];
        }
    }

    /// Sets `compareFunction`.
    #[inline]
    pub fn set_compare_function(&self, func: MTLCompareFunction) {
        // SAFETY: `self` is valid.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setCompareFunction: func];
        }
    }

    /// Sets `supportArgumentBuffers`.
    #[inline]
    pub fn set_support_argument_buffers(&self, support: bool) {
        // SAFETY: `self` is valid.
        unsafe {
            let (): () =
                msg_send![self.as_objc_ptr(), setSupportArgumentBuffers: objc_bool(support)];
        }
    }
}

impl MTLVertexDescriptor {
    /// Returns the retained vertex buffer layout descriptor array.
    #[inline]
    pub fn layouts(&self) -> Retained<MTLVertexBufferLayoutDescriptorArray> {
        // SAFETY: `self` is valid.
        let raw: *mut MTLVertexBufferLayoutDescriptorArray =
            unsafe { msg_send![self.as_objc_ptr(), layouts] };
        // SAFETY: Retains the non-null array.
        unsafe { Retained::retain_raw(raw) }.expect("MTLVertexDescriptor.layouts returned NULL")
    }

    /// Returns the retained vertex attribute descriptor array.
    #[inline]
    pub fn attributes(&self) -> Retained<MTLVertexAttributeDescriptorArray> {
        // SAFETY: `self` is valid.
        let raw: *mut MTLVertexAttributeDescriptorArray =
            unsafe { msg_send![self.as_objc_ptr(), attributes] };
        // SAFETY: Retains the non-null array.
        unsafe { Retained::retain_raw(raw) }.expect("MTLVertexDescriptor.attributes returned NULL")
    }
}

impl MTLVertexBufferLayoutDescriptor {
    /// Sets byte `stride`.
    #[inline]
    pub fn set_stride(&self, stride: NSUInteger) {
        // SAFETY: `self` is valid.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setStride: stride];
        }
    }

    /// Sets `stepFunction`.
    #[inline]
    pub fn set_step_function(&self, func: MTLVertexStepFunction) {
        // SAFETY: `self` is valid.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setStepFunction: func];
        }
    }

    /// Sets `stepRate`.
    #[inline]
    pub fn set_step_rate(&self, rate: NSUInteger) {
        // SAFETY: `self` is valid.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setStepRate: rate];
        }
    }
}

impl MTLVertexAttributeDescriptor {
    /// Sets `format`.
    #[inline]
    pub fn set_format(&self, format: MTLVertexFormat) {
        // SAFETY: `self` is valid.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setFormat: format];
        }
    }

    /// Sets byte `offset`.
    #[inline]
    pub fn set_offset(&self, offset: NSUInteger) {
        // SAFETY: `self` is valid.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setOffset: offset];
        }
    }

    /// Sets `bufferIndex`.
    #[inline]
    pub fn set_buffer_index(&self, index: NSUInteger) {
        // SAFETY: `self` is valid.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setBufferIndex: index];
        }
    }
}
