//! Objective-C wrappers for [`MTLDevice`] and [`MTLArchitecture`].

use core::ffi::c_void;
use core::ptr;

use crate::cf::{CFArray, CFArrayRef, CfRef, NSString};
#[cfg(feature = "io-surface")]
use crate::io_surface::IOSurface;
use crate::macros::{opt_ptr, responds_to};
use crate::retained::Retained;
use crate::runtime::{AnyObject, BOOL, NSUInteger, from_objc_bool};
use crate::{msg_send, sel};

use super::enums::{
    MTLArgumentBuffersTier, MTLCPUCacheMode, MTLCounterSamplingPoint, MTLGPUFamily,
    MTLHazardTrackingMode, MTLPipelineOption, MTLResourceOptions, MTLStorageMode,
};
use super::formats::MTLPixelFormat;
use super::objects::{
    MTLArchitecture, MTLBinaryArchive, MTLBinaryArchiveDescriptor, MTLBuffer, MTLCommandQueue,
    MTLCompileOptions, MTLComputePipelineDescriptor, MTLComputePipelineState,
    MTLCounterSampleBuffer, MTLCounterSampleBufferDescriptor, MTLDepthStencilDescriptor,
    MTLDepthStencilState, MTLDevice, MTLEvent, MTLLibrary, MTLRenderPipelineDescriptor,
    MTLRenderPipelineState, MTLSamplerDescriptor, MTLSamplerState, MTLSharedEvent, MTLTexture,
    MTLTextureDescriptor, MetalResult, finish_retained_err,
};
use super::types::{
    MTLResourceCPUCacheModeMask, MTLResourceCPUCacheModeShift, MTLResourceHazardTrackingModeMask,
    MTLResourceHazardTrackingModeShift, MTLResourceStorageModeMask, MTLResourceStorageModeShift,
    MTLSize,
};

/// Returns `true` when `options` carries only valid buffer resource option bits.
///
/// Rejects `MTLStorageMode::Memoryless` (valid only for render-target textures),
/// unknown bit patterns, `StorageModeManaged` when `allow_managed` is `false`
/// (Apple platforms other than macOS and Mac Catalyst), and `StorageModePrivate`
/// when `allow_private` is `false` (`newBufferWithBytes:length:options:`).
#[inline]
pub(super) const fn valid_buffer_resource_options(
    options: MTLResourceOptions,
    allow_private: bool,
    allow_managed: bool,
) -> bool {
    let bits = options.bits();
    let known_mask = MTLResourceCPUCacheModeMask
        | MTLResourceStorageModeMask
        | MTLResourceHazardTrackingModeMask;
    if (bits & !known_mask) != 0 {
        return false;
    }

    let cpu_cache = (bits & MTLResourceCPUCacheModeMask) >> MTLResourceCPUCacheModeShift;
    if cpu_cache != MTLCPUCacheMode::DefaultCache.0
        && cpu_cache != MTLCPUCacheMode::WriteCombined.0
    {
        return false;
    }

    let storage = (bits & MTLResourceStorageModeMask) >> MTLResourceStorageModeShift;
    let storage_ok = storage == MTLStorageMode::Shared.0
        || (allow_managed && storage == MTLStorageMode::Managed.0)
        || (allow_private && storage == MTLStorageMode::Private.0);
    if !storage_ok {
        return false;
    }

    let hazard = (bits & MTLResourceHazardTrackingModeMask) >> MTLResourceHazardTrackingModeShift;
    hazard == MTLHazardTrackingMode::Default.0
        || hazard == MTLHazardTrackingMode::Untracked.0
        || hazard == MTLHazardTrackingMode::Tracked.0
}

impl MTLArchitecture {
    /// Returns the retained GPU architecture name string (macOS 13+ / iOS 16+).
    #[inline]
    pub fn name(&self) -> NSString {
        // SAFETY: `self` is a valid `MTLArchitecture`.
        let raw: *const AnyObject = unsafe { msg_send![self.as_objc_ptr(), name] };
        // SAFETY: Retains the non-null toll-free bridged `NSString *`.
        unsafe { NSString::retain_ptr(raw) }.expect("MTLArchitecture.name returned NULL")
    }
}

impl MTLDevice {
    /// Returns the retained human-readable device name.
    #[inline]
    pub fn name(&self) -> NSString {
        // SAFETY: `self` is a valid `MTLDevice`.
        let raw: *const AnyObject = unsafe { msg_send![self.as_objc_ptr(), name] };
        // SAFETY: Retains the non-null toll-free bridged `NSString *`.
        unsafe { NSString::retain_ptr(raw) }.expect("MTLDevice.name returned NULL")
    }

    /// Returns the device's globally unique registry ID.
    #[inline]
    pub fn registry_id(&self) -> u64 {
        // SAFETY: `self` is a valid `MTLDevice`.
        unsafe { msg_send![self.as_objc_ptr(), registryID] }
    }

    /// Returns the device's architecture descriptor (macOS 13+ / iOS 16+),
    /// or `None` if the selector is unavailable or returns `nil`.
    #[inline]
    pub fn architecture(&self) -> Option<Retained<MTLArchitecture>> {
        let obj = self.as_objc_ptr();
        // SAFETY: `self` is a valid `MTLDevice`.
        if !unsafe { responds_to(obj, sel!(architecture)) } {
            return None;
        }
        // SAFETY: Verified above that `obj` responds to `architecture`.
        let raw: *mut MTLArchitecture = unsafe { msg_send![obj, architecture] };
        // SAFETY: Retains `raw` if non-null.
        unsafe { Retained::retain_raw(raw) }
    }

    /// Returns the maximum number of threads per threadgroup along each axis.
    #[inline]
    pub fn max_threads_per_threadgroup(&self) -> MTLSize {
        // SAFETY: `self` is a valid `MTLDevice`.
        unsafe { msg_send![self.as_objc_ptr(), maxThreadsPerThreadgroup] }
    }

    /// Returns `true` if this is a low-power GPU (macOS; returns `false` when
    /// the selector is unavailable, such as on iOS).
    #[inline]
    pub fn is_low_power(&self) -> bool {
        let obj = self.as_objc_ptr();
        // SAFETY: `self` is a valid `MTLDevice`.
        if !unsafe { responds_to(obj, sel!(isLowPower)) } {
            return false;
        }
        // SAFETY: Verified above that `obj` responds to `isLowPower`.
        let v: BOOL = unsafe { msg_send![obj, isLowPower] };
        from_objc_bool(v)
    }

    /// Returns `true` if this GPU has no attached displays (macOS; returns
    /// `false` when the selector is unavailable, such as on iOS).
    #[inline]
    pub fn is_headless(&self) -> bool {
        let obj = self.as_objc_ptr();
        // SAFETY: `self` is a valid `MTLDevice`.
        if !unsafe { responds_to(obj, sel!(isHeadless)) } {
            return false;
        }
        // SAFETY: Verified above that `obj` responds to `isHeadless`.
        let v: BOOL = unsafe { msg_send![obj, isHeadless] };
        from_objc_bool(v)
    }

    /// Returns `true` if this GPU is removable, such as an eGPU (macOS; returns
    /// `false` when the selector is unavailable, such as on iOS).
    #[inline]
    pub fn is_removable(&self) -> bool {
        let obj = self.as_objc_ptr();
        // SAFETY: `self` is a valid `MTLDevice`.
        if !unsafe { responds_to(obj, sel!(isRemovable)) } {
            return false;
        }
        // SAFETY: Verified above that `obj` responds to `isRemovable`.
        let v: BOOL = unsafe { msg_send![obj, isRemovable] };
        from_objc_bool(v)
    }

    /// Returns `true` if the CPU and GPU share unified memory.
    #[inline]
    pub fn has_unified_memory(&self) -> bool {
        // SAFETY: `self` is a valid `MTLDevice`.
        let v: BOOL = unsafe { msg_send![self.as_objc_ptr(), hasUnifiedMemory] };
        from_objc_bool(v)
    }

    /// Returns the recommended maximum working set size in bytes.
    #[inline]
    pub fn recommended_max_working_set_size(&self) -> u64 {
        // SAFETY: `self` is a valid `MTLDevice`.
        unsafe { msg_send![self.as_objc_ptr(), recommendedMaxWorkingSetSize] }
    }

    /// Returns the bytes currently allocated by this device.
    #[inline]
    pub fn current_allocated_size(&self) -> NSUInteger {
        // SAFETY: `self` is a valid `MTLDevice`.
        unsafe { msg_send![self.as_objc_ptr(), currentAllocatedSize] }
    }

    /// Returns the maximum buffer length in bytes.
    #[inline]
    pub fn max_buffer_length(&self) -> NSUInteger {
        // SAFETY: `self` is a valid `MTLDevice`.
        unsafe { msg_send![self.as_objc_ptr(), maxBufferLength] }
    }

    /// Returns the maximum threadgroup memory length in bytes.
    #[inline]
    pub fn max_threadgroup_memory_length(&self) -> NSUInteger {
        // SAFETY: `self` is a valid `MTLDevice`.
        unsafe { msg_send![self.as_objc_ptr(), maxThreadgroupMemoryLength] }
    }

    /// Returns the supported argument buffer tier.
    #[inline]
    pub fn argument_buffers_support(&self) -> MTLArgumentBuffersTier {
        // SAFETY: `self` is a valid `MTLDevice`.
        unsafe { msg_send![self.as_objc_ptr(), argumentBuffersSupport] }
    }

    /// Returns `true` if the device supports filtering 32-bit float textures.
    #[inline]
    pub fn supports_32bit_float_filtering(&self) -> bool {
        // SAFETY: `self` is a valid `MTLDevice`.
        let v: BOOL = unsafe { msg_send![self.as_objc_ptr(), supports32BitFloatFiltering] };
        from_objc_bool(v)
    }

    /// Returns `true` if the device supports BC texture compression
    /// (macOS 11+ / iOS 16.4+; returns `false` when the selector is unavailable).
    #[inline]
    pub fn supports_bc_texture_compression(&self) -> bool {
        let obj = self.as_objc_ptr();
        // SAFETY: `self` is a valid `MTLDevice`.
        if !unsafe { responds_to(obj, sel!(supportsBCTextureCompression)) } {
            return false;
        }
        // SAFETY: Verified above that `obj` responds to `supportsBCTextureCompression`.
        let v: BOOL = unsafe { msg_send![obj, supportsBCTextureCompression] };
        from_objc_bool(v)
    }

    /// Returns `true` if the device supports `family`.
    #[inline]
    pub fn supports_family(&self, family: MTLGPUFamily) -> bool {
        // SAFETY: `self` is a valid `MTLDevice`.
        let v: BOOL = unsafe { msg_send![self.as_objc_ptr(), supportsFamily: family] };
        from_objc_bool(v)
    }

    /// Returns `true` if the device supports MSAA `sample_count`.
    #[inline]
    pub fn supports_texture_sample_count(&self, sample_count: NSUInteger) -> bool {
        // SAFETY: `self` is a valid `MTLDevice`.
        let v: BOOL =
            unsafe { msg_send![self.as_objc_ptr(), supportsTextureSampleCount: sample_count] };
        from_objc_bool(v)
    }

    /// Returns `true` if the device supports counter sampling at `point`.
    #[inline]
    pub fn supports_counter_sampling(&self, point: MTLCounterSamplingPoint) -> bool {
        // SAFETY: `self` is a valid `MTLDevice`.
        let v: BOOL = unsafe { msg_send![self.as_objc_ptr(), supportsCounterSampling: point] };
        from_objc_bool(v)
    }

    /// Returns `true` if the device supports ray tracing from compute shaders.
    #[inline]
    pub fn supports_raytracing(&self) -> bool {
        // SAFETY: `self` is a valid `MTLDevice`.
        let v: BOOL = unsafe { msg_send![self.as_objc_ptr(), supportsRaytracing] };
        from_objc_bool(v)
    }

    /// Returns `true` if the device supports ray tracing from render pipelines.
    #[inline]
    pub fn supports_raytracing_from_render(&self) -> bool {
        // SAFETY: `self` is a valid `MTLDevice`.
        let v: BOOL = unsafe { msg_send![self.as_objc_ptr(), supportsRaytracingFromRender] };
        from_objc_bool(v)
    }

    /// Returns the retained `NSArray<id<MTLCounterSet>>` (bridged as `CFArray`), if exposed.
    #[inline]
    pub fn counter_sets(&self) -> Option<CfRef<CFArray>> {
        // SAFETY: `self` is a valid `MTLDevice`.
        let raw: CFArrayRef = unsafe { msg_send![self.as_objc_ptr(), counterSets] };
        // SAFETY: Retains `raw` if non-null.
        unsafe { CfRef::from_get_rule(raw) }
    }

    /// Creates a new command queue (`newCommandQueue`).
    #[inline]
    pub fn new_command_queue(&self) -> Option<Retained<MTLCommandQueue>> {
        // SAFETY: `self` is a valid `MTLDevice`; `newCommandQueue` returns `+1`.
        let raw: *mut MTLCommandQueue = unsafe { msg_send![self.as_objc_ptr(), newCommandQueue] };
        // SAFETY: `raw` is `+1` retained per the `new` method family.
        unsafe { Retained::from_retained(raw) }
    }

    /// Allocates a new zero-initialized buffer of `length` bytes.
    ///
    /// Returns `None` if `length` is `0`, exceeds [`MTLDevice::max_buffer_length`],
    /// or `options` specifies an invalid buffer storage/cache/hazard-tracking mode
    /// (such as [`MTLResourceOptions::StorageModeMemoryless`]).
    #[inline]
    pub fn new_buffer_with_length(
        &self,
        length: NSUInteger,
        options: MTLResourceOptions,
    ) -> Option<Retained<MTLBuffer>> {
        if length == 0
            || !valid_buffer_resource_options(
                options,
                true,
                cfg!(any(target_os = "macos", target_abi = "macabi")),
            )
            || length > self.max_buffer_length()
        {
            return None;
        }
        // SAFETY: `self` is a valid `MTLDevice`; `length` and `options` were validated
        // above; returns `+1` or null.
        let raw: *mut MTLBuffer =
            unsafe { msg_send![self.as_objc_ptr(), newBufferWithLength: length, options: options] };
        // SAFETY: `raw` is `+1` retained per the `new` method family.
        unsafe { Retained::from_retained(raw) }
    }

    /// Allocates a new buffer initialized by copying `length` bytes from `bytes`.
    ///
    /// Returns `None` if `bytes` is null, `length` is `0`, exceeds
    /// [`MTLDevice::max_buffer_length`], or `options` specifies a non-CPU-accessible
    /// or invalid resource option (such as [`MTLResourceOptions::StorageModePrivate`]
    /// or [`MTLResourceOptions::StorageModeMemoryless`]).
    ///
    /// # Safety
    ///
    /// `bytes` must be valid for reading `length` bytes.
    #[inline]
    pub unsafe fn new_buffer_with_bytes(
        &self,
        bytes: *const c_void,
        length: NSUInteger,
        options: MTLResourceOptions,
    ) -> Option<Retained<MTLBuffer>> {
        if bytes.is_null()
            || length == 0
            || !valid_buffer_resource_options(
                options,
                false,
                cfg!(any(target_os = "macos", target_abi = "macabi")),
            )
            || length > self.max_buffer_length()
        {
            return None;
        }
        // SAFETY: `self` is valid; `bytes`, `length`, and `options` were validated above,
        // and caller guarantees `bytes` is readable for `length` bytes.
        let raw: *mut MTLBuffer = unsafe {
            msg_send![
                self.as_objc_ptr(),
                newBufferWithBytes: bytes,
                length: length,
                options: options,
            ]
        };
        // SAFETY: `raw` is `+1` retained per the `new` method family.
        unsafe { Retained::from_retained(raw) }
    }

    /// Creates a new texture matching `descriptor`.
    ///
    /// Returns `None` without calling Metal if `descriptor`'s pixel format is
    /// [`MTLPixelFormat::Invalid`].
    ///
    /// # Safety
    ///
    /// `descriptor`'s pixel format, texture type, dimensions, mipmap level count,
    /// sample count, array length, storage mode, resource options, and usage must
    /// form a valid combination supported by `self`; otherwise Metal aborts inside
    /// `-[MTLTextureDescriptor validateWithDevice:]`.
    #[inline]
    pub unsafe fn new_texture_with_descriptor(
        &self,
        descriptor: &MTLTextureDescriptor,
    ) -> Option<Retained<MTLTexture>> {
        if descriptor.pixel_format() == MTLPixelFormat::Invalid {
            return None;
        }
        // SAFETY: `self` and `descriptor` are valid, and caller guarantees `descriptor`
        // satisfies Metal's per-device validation rules; returns `+1` or null.
        let raw: *mut MTLTexture =
            unsafe { msg_send![self.as_objc_ptr(), newTextureWithDescriptor: descriptor.as_ptr()] };
        // SAFETY: `raw` is `+1` retained per the `new` method family.
        unsafe { Retained::from_retained(raw) }
    }

    /// Creates a texture backed by a raw `IOSurfaceRef` without copying.
    ///
    /// Returns `None` without calling Metal if `descriptor`'s pixel format is
    /// [`MTLPixelFormat::Invalid`].
    ///
    /// # Safety
    ///
    /// `descriptor` must be valid for `self`, and `iosurface` must be a valid,
    /// non-null `IOSurfaceRef` compatible with `descriptor` and `plane`.
    #[inline]
    pub unsafe fn new_texture_with_iosurface_raw(
        &self,
        descriptor: &MTLTextureDescriptor,
        iosurface: *mut c_void,
        plane: NSUInteger,
    ) -> Option<Retained<MTLTexture>> {
        if descriptor.pixel_format() == MTLPixelFormat::Invalid {
            return None;
        }
        // SAFETY: `self` and `descriptor` are valid; caller guarantees `descriptor`
        // and `iosurface` validity.
        let raw: *mut MTLTexture = unsafe {
            msg_send![
                self.as_objc_ptr(),
                newTextureWithDescriptor: descriptor.as_ptr(),
                iosurface: iosurface,
                plane: plane,
            ]
        };
        // SAFETY: `raw` is `+1` retained per the `new` method family.
        unsafe { Retained::from_retained(raw) }
    }

    /// Creates a texture backed by an [`IOSurface`] without copying (requires `io-surface`).
    ///
    /// # Safety
    ///
    /// `descriptor`'s pixel format, texture type, dimensions, mipmap count,
    /// storage mode, and usage, along with `plane`, must be valid and compatible
    /// with `iosurface`'s backing store and plane layout. The caller must also
    /// ensure proper CPU/GPU synchronization for `iosurface`'s memory.
    #[cfg(feature = "io-surface")]
    #[inline]
    pub unsafe fn new_texture_with_iosurface(
        &self,
        descriptor: &MTLTextureDescriptor,
        iosurface: &IOSurface,
        plane: NSUInteger,
    ) -> Option<Retained<MTLTexture>> {
        let raw_surface = ptr::from_ref(iosurface).cast_mut().cast::<c_void>();
        // SAFETY: `iosurface` is a valid non-null `IOSurface`, and the caller
        // guarantees `descriptor` and `plane` are compatible with it.
        unsafe { self.new_texture_with_iosurface_raw(descriptor, raw_surface, plane) }
    }

    /// Creates a new sampler state from `descriptor`.
    #[inline]
    pub fn new_sampler_state(
        &self,
        descriptor: &MTLSamplerDescriptor,
    ) -> Option<Retained<MTLSamplerState>> {
        // SAFETY: `self` and `descriptor` are valid; returns `+1` or null.
        let raw: *mut MTLSamplerState = unsafe {
            msg_send![self.as_objc_ptr(), newSamplerStateWithDescriptor: descriptor.as_ptr()]
        };
        // SAFETY: `raw` is `+1` retained per the `new` method family.
        unsafe { Retained::from_retained(raw) }
    }

    /// Creates a new depth-stencil state from `descriptor`.
    #[inline]
    pub fn new_depth_stencil_state(
        &self,
        descriptor: &MTLDepthStencilDescriptor,
    ) -> Option<Retained<MTLDepthStencilState>> {
        // SAFETY: `self` and `descriptor` are valid; returns `+1` or null.
        let raw: *mut MTLDepthStencilState = unsafe {
            msg_send![self.as_objc_ptr(), newDepthStencilStateWithDescriptor: descriptor.as_ptr()]
        };
        // SAFETY: `raw` is `+1` retained per the `new` method family.
        unsafe { Retained::from_retained(raw) }
    }

    /// Compiles a shader library from Metal Shading Language `source`.
    #[inline]
    pub fn new_library_with_source(
        &self,
        source: &NSString,
        options: Option<&MTLCompileOptions>,
    ) -> MetalResult<Retained<MTLLibrary>> {
        let mut err: *mut AnyObject = ptr::null_mut();
        // SAFETY: `self`, `source`, and optional `options` are valid; `err` is an out-pointer.
        let raw: *mut MTLLibrary = unsafe {
            msg_send![
                self.as_objc_ptr(),
                newLibraryWithSource: source.as_objc_ptr(),
                options: opt_ptr(options),
                error: &raw mut err,
            ]
        };
        // SAFETY: `raw` is `+1` if non-null; `err` is autoreleased `NSError *` on failure.
        unsafe { finish_retained_err(raw, err) }
    }

    /// Loads a precompiled `.metallib` library from a `dispatch_data_t`.
    ///
    /// # Safety
    ///
    /// `data` must be a valid non-null `dispatch_data_t` object pointer.
    #[inline]
    pub unsafe fn new_library_with_data(
        &self,
        data: *const AnyObject,
    ) -> MetalResult<Retained<MTLLibrary>> {
        let mut err: *mut AnyObject = ptr::null_mut();
        // SAFETY: `self` is valid; caller guarantees `data` is a `dispatch_data_t`.
        let raw: *mut MTLLibrary =
            unsafe { msg_send![self.as_objc_ptr(), newLibraryWithData: data, error: &raw mut err] };
        // SAFETY: `raw` is `+1` if non-null; `err` is autoreleased `NSError *` on failure.
        unsafe { finish_retained_err(raw, err) }
    }

    /// Builds a render pipeline state from `descriptor` and `options`.
    #[inline]
    pub fn new_render_pipeline_state(
        &self,
        descriptor: &MTLRenderPipelineDescriptor,
        options: MTLPipelineOption,
        reflection: Option<&mut Option<Retained<AnyObject>>>,
    ) -> MetalResult<Retained<MTLRenderPipelineState>> {
        let mut refl: *mut AnyObject = ptr::null_mut();
        let refl_ptr = if reflection.is_some() {
            &raw mut refl
        } else {
            ptr::null_mut()
        };
        let mut err: *mut AnyObject = ptr::null_mut();
        // SAFETY: `self` and `descriptor` are valid; `refl_ptr` and `err` are out-pointers.
        let raw: *mut MTLRenderPipelineState = unsafe {
            msg_send![
                self.as_objc_ptr(),
                newRenderPipelineStateWithDescriptor: descriptor.as_ptr(),
                options: options,
                reflection: refl_ptr,
                error: &raw mut err,
            ]
        };
        if !raw.is_null()
            && let Some(slot) = reflection
        {
            // SAFETY: On success, Metal writes an autoreleased reflection object or null.
            *slot = unsafe { Retained::retain_raw(refl) };
        }
        // SAFETY: `raw` is `+1` if non-null; `err` is autoreleased `NSError *` on failure.
        unsafe { finish_retained_err(raw, err) }
    }

    /// Builds a compute pipeline state from `descriptor` and `options`.
    #[inline]
    pub fn new_compute_pipeline_state(
        &self,
        descriptor: &MTLComputePipelineDescriptor,
        options: MTLPipelineOption,
        reflection: Option<&mut Option<Retained<AnyObject>>>,
    ) -> MetalResult<Retained<MTLComputePipelineState>> {
        let mut refl: *mut AnyObject = ptr::null_mut();
        let refl_ptr = if reflection.is_some() {
            &raw mut refl
        } else {
            ptr::null_mut()
        };
        let mut err: *mut AnyObject = ptr::null_mut();
        // SAFETY: `self` and `descriptor` are valid; `refl_ptr` and `err` are out-pointers.
        let raw: *mut MTLComputePipelineState = unsafe {
            msg_send![
                self.as_objc_ptr(),
                newComputePipelineStateWithDescriptor: descriptor.as_ptr(),
                options: options,
                reflection: refl_ptr,
                error: &raw mut err,
            ]
        };
        if !raw.is_null()
            && let Some(slot) = reflection
        {
            // SAFETY: On success, Metal writes an autoreleased reflection object or null.
            *slot = unsafe { Retained::retain_raw(refl) };
        }
        // SAFETY: `raw` is `+1` if non-null; `err` is autoreleased `NSError *` on failure.
        unsafe { finish_retained_err(raw, err) }
    }

    /// Creates or opens a binary pipeline archive from `descriptor`.
    #[inline]
    pub fn new_binary_archive(
        &self,
        descriptor: &MTLBinaryArchiveDescriptor,
    ) -> MetalResult<Retained<MTLBinaryArchive>> {
        let mut err: *mut AnyObject = ptr::null_mut();
        // SAFETY: `self` and `descriptor` are valid; `err` is an out-pointer.
        let raw: *mut MTLBinaryArchive = unsafe {
            msg_send![
                self.as_objc_ptr(),
                newBinaryArchiveWithDescriptor: descriptor.as_ptr(),
                error: &raw mut err,
            ]
        };
        // SAFETY: `raw` is `+1` if non-null; `err` is autoreleased `NSError *` on failure.
        unsafe { finish_retained_err(raw, err) }
    }

    /// Creates a counter sample buffer from `descriptor`.
    #[inline]
    pub fn new_counter_sample_buffer(
        &self,
        descriptor: &MTLCounterSampleBufferDescriptor,
    ) -> MetalResult<Retained<MTLCounterSampleBuffer>> {
        let mut err: *mut AnyObject = ptr::null_mut();
        // SAFETY: `self` and `descriptor` are valid; `err` is an out-pointer.
        let raw: *mut MTLCounterSampleBuffer = unsafe {
            msg_send![
                self.as_objc_ptr(),
                newCounterSampleBufferWithDescriptor: descriptor.as_ptr(),
                error: &raw mut err,
            ]
        };
        // SAFETY: `raw` is `+1` if non-null; `err` is autoreleased `NSError *` on failure.
        unsafe { finish_retained_err(raw, err) }
    }

    /// Creates a device-local event (`newEvent`).
    #[inline]
    pub fn new_event(&self) -> Option<Retained<MTLEvent>> {
        // SAFETY: `self` is a valid `MTLDevice`; returns `+1` or null.
        let raw: *mut MTLEvent = unsafe { msg_send![self.as_objc_ptr(), newEvent] };
        // SAFETY: `raw` is `+1` retained per the `new` method family.
        unsafe { Retained::from_retained(raw) }
    }

    /// Creates a cross-device/CPU-visible shared event (`newSharedEvent`).
    #[inline]
    pub fn new_shared_event(&self) -> Option<Retained<MTLSharedEvent>> {
        // SAFETY: `self` is a valid `MTLDevice`; returns `+1` or null.
        let raw: *mut MTLSharedEvent = unsafe { msg_send![self.as_objc_ptr(), newSharedEvent] };
        // SAFETY: `raw` is `+1` retained per the `new` method family.
        unsafe { Retained::from_retained(raw) }
    }
}

#[cfg(test)]
#[path = "device_tests.rs"]
mod tests;
