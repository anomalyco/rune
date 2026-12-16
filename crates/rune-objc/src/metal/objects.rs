//! Opaque Objective-C protocol/class wrappers for `Metal` and shared internal helpers.

#![allow(unused_macros)]

use crate::retained::Retained;
use crate::runtime::{AnyObject, BOOL, from_objc_bool};

/// Result alias for `Metal` methods following the Objective-C `NSError **` convention.
pub type MetalResult<T> = Result<T, Option<Retained<AnyObject>>>;

/// Converts a `+1` retained pointer plus autoreleased `NSError *` out-parameter into [`MetalResult`].
///
/// # Safety
///
/// If `raw` is non-null, it must be `+1` retained of type `T`. Otherwise, if
/// `err` is non-null, it must be a valid Objective-C `NSError *` (autoreleased).
#[inline]
pub(super) unsafe fn finish_retained_err<T>(
    raw: *mut T,
    err: *mut AnyObject,
) -> MetalResult<Retained<T>> {
    // SAFETY: Caller guarantees `raw` is null or a `+1` owned `T`.
    if let Some(obj) = unsafe { Retained::from_retained(raw) } {
        Ok(obj)
    } else {
        // SAFETY: Caller guarantees `err` is null or a valid `NSError *` when `raw` is null.
        Err(unsafe { Retained::retain_raw(err) })
    }
}

/// Converts a `BOOL` return value plus autoreleased `NSError *` out-parameter into [`MetalResult`].
///
/// # Safety
///
/// When `ok` is `NO`, `err` must be null or a valid Objective-C `NSError *` (autoreleased).
#[inline]
pub(super) unsafe fn finish_bool_err(ok: BOOL, err: *mut AnyObject) -> MetalResult<()> {
    if from_objc_bool(ok) {
        Ok(())
    } else {
        // SAFETY: Caller guarantees `err` is null or a valid `NSError *` on failure.
        Err(unsafe { Retained::retain_raw(err) })
    }
}

macro_rules! impl_mtl_label {
    ($($ty:ident),+ $(,)?) => {
        $(
            impl $ty {
                /// Returns the retained debug label, if set.
                #[inline]
                pub fn label(&self) -> Option<crate::NSString> {
                    // SAFETY: `self` is a valid Metal object exposing `-label`.
                    let raw: *const crate::AnyObject =
                        unsafe { crate::msg_send![self.as_objc_ptr(), label] };
                    // SAFETY: Retains the toll-free bridged `NSString *` if non-null.
                    unsafe { crate::NSString::retain_ptr(raw) }
                }

                /// Sets the debug label (or clears it when `None`).
                #[inline]
                pub fn set_label(&self, label: Option<&crate::NSString>) {
                    // SAFETY: `self` is a valid Metal object exposing `-setLabel:`.
                    unsafe {
                        let (): () = crate::msg_send![
                            self.as_objc_ptr(),
                            setLabel: crate::macros::opt_ns_str(label)
                        ];
                    }
                }
            }
        )+
    };
}

macro_rules! impl_mtl_device {
    ($($ty:ident),+ $(,)?) => {
        $(
            impl $ty {
                /// Returns the retained [`MTLDevice`] that created this object.
                #[inline]
                pub fn device(&self) -> crate::Retained<MTLDevice> {
                    // SAFETY: `self` is a valid Metal object exposing `-device`.
                    let raw: *mut MTLDevice =
                        unsafe { crate::msg_send![self.as_objc_ptr(), device] };
                    // SAFETY: Retains the non-null owning device.
                    unsafe { crate::Retained::retain_raw(raw) }
                        .expect(concat!(stringify!($ty), ".device returned NULL"))
                }
            }
        )+
    };
}

macro_rules! impl_indexed_subscript {
    ($arr:ident => $item:ident) => {
        impl $arr {
            /// Returns the retained descriptor at `index` (`objectAtIndexedSubscript:`).
            ///
            /// # Safety
            ///
            /// `index` must be within Metal's valid attachment/slot count for this array.
            #[inline]
            pub unsafe fn object_at_indexed_subscript(
                &self,
                index: crate::NSUInteger,
            ) -> crate::Retained<$item> {
                // SAFETY: `self` is valid; caller guarantees `index` is in bounds.
                let raw: *mut $item = unsafe {
                    crate::msg_send![self.as_objc_ptr(), objectAtIndexedSubscript: index]
                };
                // SAFETY: Retains the returned descriptor.
                unsafe { crate::Retained::retain_raw(raw) }.expect(concat!(
                    stringify!($arr),
                    ".objectAtIndexedSubscript returned NULL"
                ))
            }
        }
    };
}

define_objc_type! { /// Opaque `id<MTLDevice>`.
    pub struct MTLDevice;
}
define_objc_type! { /// Opaque `MTLArchitecture`.
    pub struct MTLArchitecture;
}
define_objc_type! { /// Opaque `id<MTLCommandQueue>`.
    pub struct MTLCommandQueue;
}
define_objc_type! { /// Opaque `id<MTLCommandBuffer>`.
    pub struct MTLCommandBuffer;
}
define_objc_type! { /// Opaque `id<MTLCommandEncoder>`.
    pub struct MTLCommandEncoder;
}
define_objc_type! { /// Opaque `id<MTLRenderCommandEncoder>`.
    pub struct MTLRenderCommandEncoder;
}
define_objc_type! { /// Opaque `id<MTLComputeCommandEncoder>`.
    pub struct MTLComputeCommandEncoder;
}
define_objc_type! { /// Opaque `id<MTLBlitCommandEncoder>`.
    pub struct MTLBlitCommandEncoder;
}
define_objc_type! { /// Opaque `id<MTLResource>`.
    pub struct MTLResource;
}
define_objc_type! { /// Opaque `id<MTLBuffer>`.
    pub struct MTLBuffer;
}
define_objc_type! { /// Opaque `id<MTLTexture>`.
    pub struct MTLTexture;
}
define_objc_type! { /// Opaque `MTLTextureDescriptor`.
    pub struct MTLTextureDescriptor;
}
define_objc_type! { /// Opaque `id<MTLSamplerState>`.
    pub struct MTLSamplerState;
}
define_objc_type! { /// Opaque `MTLSamplerDescriptor`.
    pub struct MTLSamplerDescriptor;
}
define_objc_type! { /// Opaque `id<MTLLibrary>`.
    pub struct MTLLibrary;
}
define_objc_type! { /// Opaque `MTLCompileOptions`.
    pub struct MTLCompileOptions;
}
define_objc_type! { /// Opaque `id<MTLFunction>`.
    pub struct MTLFunction;
}
define_objc_type! { /// Opaque `id<MTLRenderPipelineState>`.
    pub struct MTLRenderPipelineState;
}
define_objc_type! { /// Opaque `MTLRenderPipelineDescriptor`.
    pub struct MTLRenderPipelineDescriptor;
}
define_objc_type! { /// Opaque `MTLRenderPipelineColorAttachmentDescriptor`.
    pub struct MTLRenderPipelineColorAttachmentDescriptor;
}
define_objc_type! { /// Opaque `MTLRenderPipelineColorAttachmentDescriptorArray`.
    pub struct MTLRenderPipelineColorAttachmentDescriptorArray;
}
define_objc_type! { /// Opaque `id<MTLComputePipelineState>`.
    pub struct MTLComputePipelineState;
}
define_objc_type! { /// Opaque `MTLComputePipelineDescriptor`.
    pub struct MTLComputePipelineDescriptor;
}
define_objc_type! { /// Opaque `MTLRenderPassDescriptor`.
    pub struct MTLRenderPassDescriptor;
}
define_objc_type! { /// Opaque `MTLRenderPassAttachmentDescriptor`.
    pub struct MTLRenderPassAttachmentDescriptor;
}
define_objc_type! { /// Opaque `MTLRenderPassColorAttachmentDescriptor`.
    pub struct MTLRenderPassColorAttachmentDescriptor;
}
define_objc_type! { /// Opaque `MTLRenderPassColorAttachmentDescriptorArray`.
    pub struct MTLRenderPassColorAttachmentDescriptorArray;
}
define_objc_type! { /// Opaque `MTLRenderPassDepthAttachmentDescriptor`.
    pub struct MTLRenderPassDepthAttachmentDescriptor;
}
define_objc_type! { /// Opaque `MTLRenderPassStencilAttachmentDescriptor`.
    pub struct MTLRenderPassStencilAttachmentDescriptor;
}
define_objc_type! { /// Opaque `MTLRenderPassSampleBufferAttachmentDescriptor`.
    pub struct MTLRenderPassSampleBufferAttachmentDescriptor;
}
define_objc_type! { /// Opaque `MTLRenderPassSampleBufferAttachmentDescriptorArray`.
    pub struct MTLRenderPassSampleBufferAttachmentDescriptorArray;
}
define_objc_type! { /// Opaque `MTLComputePassDescriptor`.
    pub struct MTLComputePassDescriptor;
}
define_objc_type! { /// Opaque `MTLComputePassSampleBufferAttachmentDescriptor`.
    pub struct MTLComputePassSampleBufferAttachmentDescriptor;
}
define_objc_type! { /// Opaque `MTLComputePassSampleBufferAttachmentDescriptorArray`.
    pub struct MTLComputePassSampleBufferAttachmentDescriptorArray;
}
define_objc_type! { /// Opaque `MTLBlitPassDescriptor`.
    pub struct MTLBlitPassDescriptor;
}
define_objc_type! { /// Opaque `MTLBlitPassSampleBufferAttachmentDescriptor`.
    pub struct MTLBlitPassSampleBufferAttachmentDescriptor;
}
define_objc_type! { /// Opaque `MTLBlitPassSampleBufferAttachmentDescriptorArray`.
    pub struct MTLBlitPassSampleBufferAttachmentDescriptorArray;
}
define_objc_type! { /// Opaque `id<MTLDepthStencilState>`.
    pub struct MTLDepthStencilState;
}
define_objc_type! { /// Opaque `MTLDepthStencilDescriptor`.
    pub struct MTLDepthStencilDescriptor;
}
define_objc_type! { /// Opaque `MTLStencilDescriptor`.
    pub struct MTLStencilDescriptor;
}
define_objc_type! { /// Opaque `MTLVertexDescriptor`.
    pub struct MTLVertexDescriptor;
}
define_objc_type! { /// Opaque `MTLVertexBufferLayoutDescriptor`.
    pub struct MTLVertexBufferLayoutDescriptor;
}
define_objc_type! { /// Opaque `MTLVertexBufferLayoutDescriptorArray`.
    pub struct MTLVertexBufferLayoutDescriptorArray;
}
define_objc_type! { /// Opaque `MTLVertexAttributeDescriptor`.
    pub struct MTLVertexAttributeDescriptor;
}
define_objc_type! { /// Opaque `MTLVertexAttributeDescriptorArray`.
    pub struct MTLVertexAttributeDescriptorArray;
}
define_objc_type! { /// Opaque `id<MTLBinaryArchive>`.
    pub struct MTLBinaryArchive;
}
define_objc_type! { /// Opaque `MTLBinaryArchiveDescriptor`.
    pub struct MTLBinaryArchiveDescriptor;
}
define_objc_type! { /// Opaque `id<MTLDrawable>`.
    pub struct MTLDrawable;
}
define_objc_type! { /// Opaque `id<MTLEvent>`.
    pub struct MTLEvent;
}
define_objc_type! { /// Opaque `id<MTLSharedEvent>`.
    pub struct MTLSharedEvent;
}
define_objc_type! { /// Opaque `id<MTLCounterSet>`.
    pub struct MTLCounterSet;
}
define_objc_type! { /// Opaque `id<MTLCounterSampleBuffer>`.
    pub struct MTLCounterSampleBuffer;
}
define_objc_type! { /// Opaque `MTLCounterSampleBufferDescriptor`.
    pub struct MTLCounterSampleBufferDescriptor;
}

impl_objc_deref!(MTLRenderCommandEncoder => MTLCommandEncoder);
impl_objc_deref!(MTLComputeCommandEncoder => MTLCommandEncoder);
impl_objc_deref!(MTLBlitCommandEncoder => MTLCommandEncoder);
impl_objc_deref!(MTLBuffer => MTLResource);
impl_objc_deref!(MTLTexture => MTLResource);
impl_objc_deref!(MTLSharedEvent => MTLEvent);
impl_objc_deref!(MTLRenderPassColorAttachmentDescriptor => MTLRenderPassAttachmentDescriptor);
impl_objc_deref!(MTLRenderPassDepthAttachmentDescriptor => MTLRenderPassAttachmentDescriptor);
impl_objc_deref!(MTLRenderPassStencilAttachmentDescriptor => MTLRenderPassAttachmentDescriptor);

impl_objc_new!(MTLTextureDescriptor);
impl_objc_new!(MTLSamplerDescriptor);
impl_objc_new!(MTLCompileOptions);
impl_objc_new!(MTLRenderPipelineDescriptor);
impl_objc_new!(MTLComputePipelineDescriptor);
impl_objc_new!(MTLRenderPassDescriptor);
impl_objc_new!(MTLComputePassDescriptor);
impl_objc_new!(MTLBlitPassDescriptor);
impl_objc_new!(MTLDepthStencilDescriptor);
impl_objc_new!(MTLStencilDescriptor);
impl_objc_new!(MTLVertexDescriptor);
impl_objc_new!(MTLBinaryArchiveDescriptor);
impl_objc_new!(MTLCounterSampleBufferDescriptor);

impl_indexed_subscript!(
    MTLRenderPipelineColorAttachmentDescriptorArray => MTLRenderPipelineColorAttachmentDescriptor
);
impl_indexed_subscript!(
    MTLRenderPassColorAttachmentDescriptorArray => MTLRenderPassColorAttachmentDescriptor
);
impl_indexed_subscript!(
    MTLRenderPassSampleBufferAttachmentDescriptorArray => MTLRenderPassSampleBufferAttachmentDescriptor
);
impl_indexed_subscript!(
    MTLComputePassSampleBufferAttachmentDescriptorArray => MTLComputePassSampleBufferAttachmentDescriptor
);
impl_indexed_subscript!(
    MTLBlitPassSampleBufferAttachmentDescriptorArray => MTLBlitPassSampleBufferAttachmentDescriptor
);
impl_indexed_subscript!(
    MTLVertexBufferLayoutDescriptorArray => MTLVertexBufferLayoutDescriptor
);
impl_indexed_subscript!(
    MTLVertexAttributeDescriptorArray => MTLVertexAttributeDescriptor
);

impl_mtl_label!(
    MTLCommandQueue,
    MTLCommandBuffer,
    MTLCommandEncoder,
    MTLResource,
    MTLSamplerDescriptor,
    MTLLibrary,
    MTLFunction,
    MTLRenderPipelineDescriptor,
    MTLComputePipelineDescriptor,
    MTLDepthStencilDescriptor,
    MTLBinaryArchive,
    MTLEvent,
    MTLCounterSampleBufferDescriptor,
);

impl_mtl_device!(
    MTLCommandQueue,
    MTLCommandBuffer,
    MTLCommandEncoder,
    MTLResource,
    MTLSamplerState,
    MTLLibrary,
    MTLFunction,
    MTLRenderPipelineState,
    MTLComputePipelineState,
    MTLDepthStencilState,
    MTLBinaryArchive,
    MTLCounterSampleBuffer,
);
