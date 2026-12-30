//! Objective-C wrappers for [`MTLResource`], [`MTLBuffer`], [`MTLTexture`],
//! [`MTLTextureDescriptor`], shaders/libraries, binary archives, and counters.

use core::ffi::c_void;
use core::ptr;

use crate::cf::{CFArray, CFArrayRef, CfRef, NSString};
use crate::macros::opt_ptr;
use crate::msg_send;
use crate::retained::Retained;
use crate::runtime::{AnyObject, BOOL, NSRange, NSUInteger, objc_bool};

use super::enums::{
    MTLLanguageVersion, MTLPurgeableState, MTLResourceOptions, MTLStorageMode, MTLTextureType,
    MTLTextureUsage,
};
use super::formats::MTLPixelFormat;
use super::objects::{
    MTLBinaryArchive, MTLBinaryArchiveDescriptor, MTLBuffer, MTLCompileOptions,
    MTLComputePipelineDescriptor, MTLCounterSampleBuffer, MTLCounterSampleBufferDescriptor,
    MTLCounterSet, MTLFunction, MTLLibrary, MTLRenderPipelineDescriptor, MTLResource, MTLTexture,
    MTLTextureDescriptor, MetalResult, finish_bool_err,
};
use super::types::{MTLRegion, MTLResourceID};

impl MTLResource {
    /// Returns the resource storage mode.
    #[inline]
    pub fn storage_mode(&self) -> MTLStorageMode {
        // SAFETY: `self` is a valid `MTLResource`.
        unsafe { msg_send![self.as_objc_ptr(), storageMode] }
    }

    /// Sets the purgeable state and returns the previous state.
    #[inline]
    pub fn set_purgeable_state(&self, state: MTLPurgeableState) -> MTLPurgeableState {
        // SAFETY: `self` is a valid `MTLResource`.
        unsafe { msg_send![self.as_objc_ptr(), setPurgeableState: state] }
    }

    /// Returns the actual size in bytes allocated for this resource.
    #[inline]
    pub fn allocated_size(&self) -> NSUInteger {
        // SAFETY: `self` is a valid `MTLResource`.
        unsafe { msg_send![self.as_objc_ptr(), allocatedSize] }
    }
}

impl MTLBuffer {
    /// Returns the logical length of the buffer in bytes.
    #[inline]
    pub fn length(&self) -> NSUInteger {
        // SAFETY: `self` is a valid `MTLBuffer`.
        unsafe { msg_send![self.as_objc_ptr(), length] }
    }

    /// Returns the CPU-accessible pointer for shared/managed buffers (null for private buffers).
    #[inline]
    pub fn contents(&self) -> *mut c_void {
        // SAFETY: `self` is a valid `MTLBuffer`.
        unsafe { msg_send![self.as_objc_ptr(), contents] }
    }

    /// Notifies Metal that the CPU modified `range` of a managed buffer (macOS only).
    ///
    /// # Safety
    ///
    /// `self` must use [`MTLStorageMode::Managed`], and
    /// `range.location + range.length` must not overflow and must be
    /// `<= self.length()`.
    #[cfg(target_os = "macos")]
    #[inline]
    pub unsafe fn did_modify_range(&self, range: NSRange) {
        // SAFETY: Caller guarantees `self` has `MTLStorageMode::Managed` and `range` is in bounds.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), didModifyRange: range];
        }
    }
}

impl MTLTexture {
    /// Returns the GPU resource ID for encoding into a Metal 3 argument buffer (`gpuResourceID`).
    #[inline]
    pub fn gpu_resource_id(&self) -> MTLResourceID {
        // SAFETY: `self` is a valid `MTLTexture` on a Metal 3 (macOS 13+ / iOS 16+) device.
        unsafe { msg_send![self.as_objc_ptr(), gpuResourceID] }
    }

    /// Returns the texture type.
    #[inline]
    pub fn texture_type(&self) -> MTLTextureType {
        // SAFETY: `self` is a valid `MTLTexture`.
        unsafe { msg_send![self.as_objc_ptr(), textureType] }
    }

    /// Returns the texture pixel format.
    #[inline]
    pub fn pixel_format(&self) -> MTLPixelFormat {
        // SAFETY: `self` is a valid `MTLTexture`.
        unsafe { msg_send![self.as_objc_ptr(), pixelFormat] }
    }

    /// Returns the texture width in texels.
    #[inline]
    pub fn width(&self) -> NSUInteger {
        // SAFETY: `self` is a valid `MTLTexture`.
        unsafe { msg_send![self.as_objc_ptr(), width] }
    }

    /// Returns the texture height in texels.
    #[inline]
    pub fn height(&self) -> NSUInteger {
        // SAFETY: `self` is a valid `MTLTexture`.
        unsafe { msg_send![self.as_objc_ptr(), height] }
    }

    /// Returns the texture depth in texels.
    #[inline]
    pub fn depth(&self) -> NSUInteger {
        // SAFETY: `self` is a valid `MTLTexture`.
        unsafe { msg_send![self.as_objc_ptr(), depth] }
    }

    /// Returns the number of mipmap levels.
    #[inline]
    pub fn mipmap_level_count(&self) -> NSUInteger {
        // SAFETY: `self` is a valid `MTLTexture`.
        unsafe { msg_send![self.as_objc_ptr(), mipmapLevelCount] }
    }

    /// Returns the MSAA sample count.
    #[inline]
    pub fn sample_count(&self) -> NSUInteger {
        // SAFETY: `self` is a valid `MTLTexture`.
        unsafe { msg_send![self.as_objc_ptr(), sampleCount] }
    }

    /// Returns the array layer count.
    #[inline]
    pub fn array_length(&self) -> NSUInteger {
        // SAFETY: `self` is a valid `MTLTexture`.
        unsafe { msg_send![self.as_objc_ptr(), arrayLength] }
    }

    /// Returns the usage flags.
    #[inline]
    pub fn usage(&self) -> MTLTextureUsage {
        // SAFETY: `self` is a valid `MTLTexture`.
        unsafe { msg_send![self.as_objc_ptr(), usage] }
    }

    /// Copies texels from `region` into `pixel_bytes`.
    ///
    /// # Safety
    ///
    /// `pixel_bytes` must be writable for the full region given the strides, and
    /// `region`/`mipmap_level`/`slice` must be in bounds.
    #[inline]
    pub unsafe fn get_bytes(
        &self,
        pixel_bytes: *mut c_void,
        bytes_per_row: NSUInteger,
        bytes_per_image: NSUInteger,
        region: MTLRegion,
        mipmap_level: NSUInteger,
        slice: NSUInteger,
    ) {
        // SAFETY: Caller guarantees destination buffer size and region bounds.
        unsafe {
            let (): () = msg_send![
                self.as_objc_ptr(),
                getBytes: pixel_bytes,
                bytesPerRow: bytes_per_row,
                bytesPerImage: bytes_per_image,
                fromRegion: region,
                mipmapLevel: mipmap_level,
                slice: slice,
            ];
        }
    }

    /// Uploads texels from `pixel_bytes` into `region`.
    ///
    /// # Safety
    ///
    /// `pixel_bytes` must be readable for the full region given the strides, and
    /// `region`/`mipmap_level`/`slice` must be in bounds.
    #[inline]
    pub unsafe fn replace_region(
        &self,
        region: MTLRegion,
        mipmap_level: NSUInteger,
        slice: NSUInteger,
        pixel_bytes: *const c_void,
        bytes_per_row: NSUInteger,
        bytes_per_image: NSUInteger,
    ) {
        // SAFETY: Caller guarantees source buffer size and region bounds.
        unsafe {
            let (): () = msg_send![
                self.as_objc_ptr(),
                replaceRegion: region,
                mipmapLevel: mipmap_level,
                slice: slice,
                withBytes: pixel_bytes,
                bytesPerRow: bytes_per_row,
                bytesPerImage: bytes_per_image,
            ];
        }
    }

    /// Creates a new texture view sharing `self`'s storage over `levels` and `slices`.
    ///
    /// # Safety
    ///
    /// `levels` and `slices` must be within bounds and `pixel_format`/`texture_type`
    /// must be compatible with `self`.
    #[inline]
    pub unsafe fn new_texture_view(
        &self,
        pixel_format: MTLPixelFormat,
        texture_type: MTLTextureType,
        levels: NSRange,
        slices: NSRange,
    ) -> Option<Retained<MTLTexture>> {
        if pixel_format == MTLPixelFormat::Invalid {
            return None;
        }
        // SAFETY: Caller guarantees view compatibility and ranges; returns `+1` or null.
        let raw: *mut MTLTexture = unsafe {
            msg_send![
                self.as_objc_ptr(),
                newTextureViewWithPixelFormat: pixel_format,
                textureType: texture_type,
                levels: levels,
                slices: slices,
            ]
        };
        // SAFETY: `raw` is `+1` retained per the `new` method family.
        unsafe { Retained::from_retained(raw) }
    }
}

impl MTLTextureDescriptor {
    /// Sets `textureType`.
    #[inline]
    pub fn set_texture_type(&self, texture_type: MTLTextureType) {
        // SAFETY: `self` is a valid `MTLTextureDescriptor`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setTextureType: texture_type];
        }
    }

    /// Returns `pixelFormat`.
    #[inline]
    pub fn pixel_format(&self) -> MTLPixelFormat {
        // SAFETY: `self` is a valid `MTLTextureDescriptor`.
        unsafe { msg_send![self.as_objc_ptr(), pixelFormat] }
    }

    /// Sets `pixelFormat`.
    #[inline]
    pub fn set_pixel_format(&self, pixel_format: MTLPixelFormat) {
        // SAFETY: `self` is a valid `MTLTextureDescriptor`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setPixelFormat: pixel_format];
        }
    }

    /// Sets `width` (must be `>= 1`).
    ///
    /// # Safety
    ///
    /// `width` must satisfy Metal's texture dimension constraints.
    #[inline]
    pub unsafe fn set_width(&self, width: NSUInteger) {
        // SAFETY: Caller guarantees valid `width`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setWidth: width];
        }
    }

    /// Sets `height` (must be `>= 1`).
    ///
    /// # Safety
    ///
    /// `height` must satisfy Metal's texture dimension constraints.
    #[inline]
    pub unsafe fn set_height(&self, height: NSUInteger) {
        // SAFETY: Caller guarantees valid `height`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setHeight: height];
        }
    }

    /// Sets `depth` (must be `>= 1`).
    ///
    /// # Safety
    ///
    /// `depth` must satisfy Metal's texture dimension constraints.
    #[inline]
    pub unsafe fn set_depth(&self, depth: NSUInteger) {
        // SAFETY: Caller guarantees valid `depth`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setDepth: depth];
        }
    }

    /// Sets `mipmapLevelCount`.
    ///
    /// # Safety
    ///
    /// `count` must be `>= 1` and within the dimension-derived mipmap count.
    #[inline]
    pub unsafe fn set_mipmap_level_count(&self, count: NSUInteger) {
        // SAFETY: Caller guarantees valid mipmap count.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setMipmapLevelCount: count];
        }
    }

    /// Sets `sampleCount`.
    ///
    /// # Safety
    ///
    /// `count` must be a supported sample count for the target device.
    #[inline]
    pub unsafe fn set_sample_count(&self, count: NSUInteger) {
        // SAFETY: Caller guarantees valid sample count.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setSampleCount: count];
        }
    }

    /// Sets `arrayLength`.
    ///
    /// # Safety
    ///
    /// `length` must satisfy Metal's array length constraints.
    #[inline]
    pub unsafe fn set_array_length(&self, length: NSUInteger) {
        // SAFETY: Caller guarantees valid array length.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setArrayLength: length];
        }
    }

    /// Sets `resourceOptions`.
    #[inline]
    pub fn set_resource_options(&self, options: MTLResourceOptions) {
        // SAFETY: `self` is a valid `MTLTextureDescriptor`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setResourceOptions: options];
        }
    }

    /// Sets `storageMode`.
    #[inline]
    pub fn set_storage_mode(&self, mode: MTLStorageMode) {
        // SAFETY: `self` is a valid `MTLTextureDescriptor`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setStorageMode: mode];
        }
    }

    /// Sets `usage`.
    #[inline]
    pub fn set_usage(&self, usage: MTLTextureUsage) {
        // SAFETY: `self` is a valid `MTLTextureDescriptor`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setUsage: usage];
        }
    }
}

impl MTLCompileOptions {
    /// Enables or disables fast-math optimizations.
    #[inline]
    pub fn set_fast_math_enabled(&self, enabled: bool) {
        // SAFETY: `self` is a valid `MTLCompileOptions`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setFastMathEnabled: objc_bool(enabled)];
        }
    }

    /// Sets the target MSL `languageVersion`.
    #[inline]
    pub fn set_language_version(&self, version: MTLLanguageVersion) {
        // SAFETY: `self` is a valid `MTLCompileOptions`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setLanguageVersion: version];
        }
    }

    /// Enables or disables `preserveInvariance`.
    #[inline]
    pub fn set_preserve_invariance(&self, preserve: bool) {
        // SAFETY: `self` is a valid `MTLCompileOptions`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setPreserveInvariance: objc_bool(preserve)];
        }
    }
}

impl MTLLibrary {
    /// Looks up a shader function by `name` (`newFunctionWithName:`).
    #[inline]
    pub fn new_function_with_name(&self, name: &NSString) -> Option<Retained<MTLFunction>> {
        // SAFETY: `self` and `name` are valid; returns `+1` or null.
        let raw: *mut MTLFunction =
            unsafe { msg_send![self.as_objc_ptr(), newFunctionWithName: name.as_objc_ptr()] };
        // SAFETY: `raw` is `+1` retained per the `new` method family.
        unsafe { Retained::from_retained(raw) }
    }

    /// Returns the retained `NSArray<NSString *>` (bridged as `CFArray`) of entry-point names.
    #[inline]
    pub fn function_names(&self) -> CfRef<CFArray> {
        // SAFETY: `self` is a valid `MTLLibrary`.
        let raw: CFArrayRef = unsafe { msg_send![self.as_objc_ptr(), functionNames] };
        // SAFETY: Retains the non-null `NSArray *`.
        unsafe { CfRef::from_get_rule(raw) }.expect("MTLLibrary.functionNames returned NULL")
    }
}

impl MTLFunction {
    /// Returns the retained function name string.
    #[inline]
    pub fn name(&self) -> NSString {
        // SAFETY: `self` is a valid `MTLFunction`.
        let raw: *const AnyObject = unsafe { msg_send![self.as_objc_ptr(), name] };
        // SAFETY: Retains the non-null toll-free bridged `NSString *`.
        unsafe { NSString::retain_ptr(raw) }.expect("MTLFunction.name returned NULL")
    }
}

impl MTLBinaryArchiveDescriptor {
    /// Sets the file `url` (`NSURL *`, or null for an empty in-memory archive).
    ///
    /// # Safety
    ///
    /// `url` must be null or a valid `NSURL *`.
    #[inline]
    pub unsafe fn set_url(&self, url: *const AnyObject) {
        // SAFETY: `self` is valid; caller guarantees `url` is null or a valid `NSURL *`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setUrl: url];
        }
    }
}

impl MTLBinaryArchive {
    /// Adds render pipeline functions described by `descriptor` into this archive.
    #[inline]
    pub fn add_render_pipeline_functions(
        &self,
        descriptor: &MTLRenderPipelineDescriptor,
    ) -> MetalResult<()> {
        let mut err: *mut AnyObject = ptr::null_mut();
        // SAFETY: `self` and `descriptor` are valid; returns `BOOL`.
        let ok: BOOL = unsafe {
            msg_send![
                self.as_objc_ptr(),
                addRenderPipelineFunctionsWithDescriptor: descriptor.as_ptr(),
                error: &raw mut err,
            ]
        };
        // SAFETY: `err` is autoreleased `NSError *` on failure.
        unsafe { finish_bool_err(ok, err) }
    }

    /// Adds compute pipeline functions described by `descriptor` into this archive.
    #[inline]
    pub fn add_compute_pipeline_functions(
        &self,
        descriptor: &MTLComputePipelineDescriptor,
    ) -> MetalResult<()> {
        let mut err: *mut AnyObject = ptr::null_mut();
        // SAFETY: `self` and `descriptor` are valid; returns `BOOL`.
        let ok: BOOL = unsafe {
            msg_send![
                self.as_objc_ptr(),
                addComputePipelineFunctionsWithDescriptor: descriptor.as_ptr(),
                error: &raw mut err,
            ]
        };
        // SAFETY: `err` is autoreleased `NSError *` on failure.
        unsafe { finish_bool_err(ok, err) }
    }

    /// Serializes this archive to `url` (`NSURL *`).
    ///
    /// # Safety
    ///
    /// `url` must be a valid non-null file `NSURL *`.
    #[inline]
    pub unsafe fn serialize_to_url(&self, url: *const AnyObject) -> MetalResult<()> {
        let mut err: *mut AnyObject = ptr::null_mut();
        // SAFETY: `self` is valid; caller guarantees `url` is a valid `NSURL *`.
        let ok: BOOL =
            unsafe { msg_send![self.as_objc_ptr(), serializeToURL: url, error: &raw mut err] };
        // SAFETY: `err` is autoreleased `NSError *` on failure.
        unsafe { finish_bool_err(ok, err) }
    }
}

impl MTLCounterSet {
    /// Returns the retained counter set name (e.g. `"timestamp"`).
    #[inline]
    pub fn name(&self) -> NSString {
        // SAFETY: `self` is a valid `MTLCounterSet`.
        let raw: *const AnyObject = unsafe { msg_send![self.as_objc_ptr(), name] };
        // SAFETY: Retains the non-null toll-free bridged `NSString *`.
        unsafe { NSString::retain_ptr(raw) }.expect("MTLCounterSet.name returned NULL")
    }
}

impl MTLCounterSampleBufferDescriptor {
    /// Sets the counter set to sample.
    #[inline]
    pub fn set_counter_set(&self, counter_set: Option<&MTLCounterSet>) {
        // SAFETY: `self` and optional `counter_set` are valid.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setCounterSet: opt_ptr(counter_set)];
        }
    }

    /// Sets the sample buffer storage mode.
    #[inline]
    pub fn set_storage_mode(&self, mode: MTLStorageMode) {
        // SAFETY: `self` is valid.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setStorageMode: mode];
        }
    }

    /// Sets the number of samples in the buffer.
    ///
    /// # Safety
    ///
    /// `count` must be within device limits.
    #[inline]
    pub unsafe fn set_sample_count(&self, count: NSUInteger) {
        // SAFETY: Caller guarantees valid sample count.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setSampleCount: count];
        }
    }
}

impl MTLCounterSampleBuffer {
    /// Returns the retained sample buffer label, if set.
    #[inline]
    pub fn label(&self) -> Option<NSString> {
        // SAFETY: `self` is a valid `MTLCounterSampleBuffer`.
        let raw: *const AnyObject = unsafe { msg_send![self.as_objc_ptr(), label] };
        // SAFETY: Retains the toll-free bridged `NSString *` if non-null.
        unsafe { NSString::retain_ptr(raw) }
    }

    /// Returns the number of samples held by this buffer.
    #[inline]
    pub fn sample_count(&self) -> NSUInteger {
        // SAFETY: `self` is a valid `MTLCounterSampleBuffer`.
        unsafe { msg_send![self.as_objc_ptr(), sampleCount] }
    }
}
