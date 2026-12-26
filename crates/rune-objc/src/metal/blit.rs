//! Objective-C wrappers for [`MTLBlitCommandEncoder`].

use crate::msg_send;
use crate::runtime::{NSRange, NSUInteger, objc_bool};

use super::enums::MTLBlitOption;
#[cfg(target_os = "macos")]
use super::objects::MTLResource;
use super::objects::{MTLBlitCommandEncoder, MTLBuffer, MTLCounterSampleBuffer, MTLTexture};
use super::types::{MTLOrigin, MTLSize};

impl MTLBlitCommandEncoder {
    /// Synchronizes a managed resource from GPU to CPU (macOS only).
    ///
    /// # Safety
    ///
    /// `resource` must use [`MTLStorageMode::Managed`](super::MTLStorageMode::Managed)
    /// and belong to the same device as `self`, and encoding must still be active.
    #[cfg(target_os = "macos")]
    #[inline]
    pub unsafe fn synchronize_resource(&self, resource: &MTLResource) {
        // SAFETY: `self` and `resource` are valid; caller guarantees managed storage mode and active encoding.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), synchronizeResource: resource.as_ptr()];
        }
    }

    /// Copies `size` bytes between two buffers.
    ///
    /// # Safety
    ///
    /// Source and destination byte ranges must be in bounds.
    #[inline]
    pub unsafe fn copy_from_buffer_to_buffer(
        &self,
        source_buffer: &MTLBuffer,
        source_offset: NSUInteger,
        destination_buffer: &MTLBuffer,
        destination_offset: NSUInteger,
        size: NSUInteger,
    ) {
        // SAFETY: Caller guarantees copy ranges are in bounds.
        unsafe {
            let (): () = msg_send![
                self.as_objc_ptr(),
                copyFromBuffer: source_buffer.as_ptr(),
                sourceOffset: source_offset,
                toBuffer: destination_buffer.as_ptr(),
                destinationOffset: destination_offset,
                size: size,
            ];
        }
    }

    /// Copies image data from a buffer into a texture (default blit options).
    ///
    /// # Safety
    ///
    /// Source range, strides, and destination subresource region must be in bounds.
    #[inline]
    pub unsafe fn copy_from_buffer_to_texture(
        &self,
        source_buffer: &MTLBuffer,
        source_offset: NSUInteger,
        source_bytes_per_row: NSUInteger,
        source_bytes_per_image: NSUInteger,
        source_size: MTLSize,
        destination_texture: &MTLTexture,
        destination_slice: NSUInteger,
        destination_level: NSUInteger,
        destination_origin: MTLOrigin,
    ) {
        // SAFETY: Caller guarantees valid source and destination bounds.
        unsafe {
            let (): () = msg_send![
                self.as_objc_ptr(),
                copyFromBuffer: source_buffer.as_ptr(),
                sourceOffset: source_offset,
                sourceBytesPerRow: source_bytes_per_row,
                sourceBytesPerImage: source_bytes_per_image,
                sourceSize: source_size,
                toTexture: destination_texture.as_ptr(),
                destinationSlice: destination_slice,
                destinationLevel: destination_level,
                destinationOrigin: destination_origin,
            ];
        }
    }

    /// Copies image data from a buffer into a texture with explicit `options`.
    ///
    /// # Safety
    ///
    /// Source range, strides, and destination subresource region must be in bounds.
    #[inline]
    pub unsafe fn copy_from_buffer_to_texture_with_options(
        &self,
        source_buffer: &MTLBuffer,
        source_offset: NSUInteger,
        source_bytes_per_row: NSUInteger,
        source_bytes_per_image: NSUInteger,
        source_size: MTLSize,
        destination_texture: &MTLTexture,
        destination_slice: NSUInteger,
        destination_level: NSUInteger,
        destination_origin: MTLOrigin,
        options: MTLBlitOption,
    ) {
        // SAFETY: Caller guarantees valid source and destination bounds.
        unsafe {
            let (): () = msg_send![
                self.as_objc_ptr(),
                copyFromBuffer: source_buffer.as_ptr(),
                sourceOffset: source_offset,
                sourceBytesPerRow: source_bytes_per_row,
                sourceBytesPerImage: source_bytes_per_image,
                sourceSize: source_size,
                toTexture: destination_texture.as_ptr(),
                destinationSlice: destination_slice,
                destinationLevel: destination_level,
                destinationOrigin: destination_origin,
                options: options,
            ];
        }
    }

    /// Copies image data from a texture into a buffer.
    ///
    /// # Safety
    ///
    /// Source subresource region, destination range, and strides must be in bounds.
    #[inline]
    pub unsafe fn copy_from_texture_to_buffer(
        &self,
        source_texture: &MTLTexture,
        source_slice: NSUInteger,
        source_level: NSUInteger,
        source_origin: MTLOrigin,
        source_size: MTLSize,
        destination_buffer: &MTLBuffer,
        destination_offset: NSUInteger,
        destination_bytes_per_row: NSUInteger,
        destination_bytes_per_image: NSUInteger,
        options: MTLBlitOption,
    ) {
        // SAFETY: Caller guarantees valid source and destination bounds.
        unsafe {
            let (): () = msg_send![
                self.as_objc_ptr(),
                copyFromTexture: source_texture.as_ptr(),
                sourceSlice: source_slice,
                sourceLevel: source_level,
                sourceOrigin: source_origin,
                sourceSize: source_size,
                toBuffer: destination_buffer.as_ptr(),
                destinationOffset: destination_offset,
                destinationBytesPerRow: destination_bytes_per_row,
                destinationBytesPerImage: destination_bytes_per_image,
                options: options,
            ];
        }
    }

    /// Copies image data between two textures.
    ///
    /// # Safety
    ///
    /// Source and destination subresource regions must be in bounds and compatible.
    #[inline]
    pub unsafe fn copy_from_texture_to_texture(
        &self,
        source_texture: &MTLTexture,
        source_slice: NSUInteger,
        source_level: NSUInteger,
        source_origin: MTLOrigin,
        source_size: MTLSize,
        destination_texture: &MTLTexture,
        destination_slice: NSUInteger,
        destination_level: NSUInteger,
        destination_origin: MTLOrigin,
    ) {
        // SAFETY: Caller guarantees valid source and destination bounds.
        unsafe {
            let (): () = msg_send![
                self.as_objc_ptr(),
                copyFromTexture: source_texture.as_ptr(),
                sourceSlice: source_slice,
                sourceLevel: source_level,
                sourceOrigin: source_origin,
                sourceSize: source_size,
                toTexture: destination_texture.as_ptr(),
                destinationSlice: destination_slice,
                destinationLevel: destination_level,
                destinationOrigin: destination_origin,
            ];
        }
    }

    /// Generates mipmaps for `texture`.
    ///
    /// # Safety
    ///
    /// `texture` must belong to the same device as `self`, have
    /// `mipmap_level_count() > 1`, and use a color-renderable, filterable pixel
    /// format; encoding must still be active.
    #[inline]
    pub unsafe fn generate_mipmaps_for_texture(&self, texture: &MTLTexture) {
        // SAFETY: `self` and `texture` are valid; caller guarantees mipmap preconditions and active encoding.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), generateMipmapsForTexture: texture.as_ptr()];
        }
    }

    /// Fills `range` in `buffer` with constant byte `value`.
    ///
    /// # Safety
    ///
    /// `range.length` must be non-zero, `range.location + range.length` must not
    /// overflow and must be `<= buffer.length()`, `buffer` must belong to the
    /// same device as `self`, and encoding must still be active.
    #[inline]
    pub unsafe fn fill_buffer(&self, buffer: &MTLBuffer, range: NSRange, value: u8) {
        // SAFETY: `self` and `buffer` are valid; caller guarantees in-bounds non-empty `range` and active encoding.
        unsafe {
            let (): () = msg_send![
                self.as_objc_ptr(),
                fillBuffer: buffer.as_ptr(),
                range: range,
                value: value,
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

    /// Resolves counter samples in `range` from `sample_buffer` into `destination_buffer`.
    ///
    /// # Safety
    ///
    /// `range` and `destination_offset` must be in bounds.
    #[inline]
    pub unsafe fn resolve_counters(
        &self,
        sample_buffer: &MTLCounterSampleBuffer,
        range: NSRange,
        destination_buffer: &MTLBuffer,
        destination_offset: NSUInteger,
    ) {
        // SAFETY: Caller guarantees valid range and destination bounds.
        unsafe {
            let (): () = msg_send![
                self.as_objc_ptr(),
                resolveCounters: sample_buffer.as_ptr(),
                inRange: range,
                destinationBuffer: destination_buffer.as_ptr(),
                destinationOffset: destination_offset,
            ];
        }
    }
}
