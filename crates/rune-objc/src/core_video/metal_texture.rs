//! `CVMetalTextureCache`, `CVMetalTexture`, and [`OwnedCVMetalTexture`]
//! wrappers (requires `metal`).

use core::ops::Deref;
use core::ptr;

use crate::cf::{CFDictionary, CFTypeID, CfRef, kCFAllocatorDefault};
use crate::macros::opt_ptr;
use crate::metal::{MTLDevice, MTLPixelFormat, MTLTexture};
use crate::retained::Retained;

use super::sys::{
    CVImageBuffer, CVMetalTexture, CVMetalTextureCache, CVMetalTextureCacheCreate,
    CVMetalTextureCacheCreateTextureFromImage, CVMetalTextureCacheFlush,
    CVMetalTextureCacheGetTypeID, CVMetalTextureGetTexture, CVMetalTextureGetTypeID,
    CVMetalTextureIsFlipped,
};
use super::types::{CVOptionFlags, CVReturn, kCVReturnError, kCVReturnSuccess};

/// An [`MTLTexture`] paired with a retained [`CfRef<CVMetalTexture>`] guard.
///
/// Per Apple's `CoreVideo` documentation, the backing `CVMetalTexture` must
/// remain retained for as long as the GPU or caller uses the underlying
/// `MTLTexture` so `CVMetalTextureCacheFlush` cannot recycle the texture
/// prematurely. `texture` is declared before `cv_texture` so Rust drops the
/// `MTLTexture` reference first.
#[derive(Clone, Debug)]
pub struct OwnedCVMetalTexture {
    texture: Retained<MTLTexture>,
    cv_texture: CfRef<CVMetalTexture>,
}

impl OwnedCVMetalTexture {
    /// Borrows the underlying [`MTLTexture`].
    #[inline]
    pub fn texture(&self) -> &MTLTexture {
        &self.texture
    }

    /// Borrows the retained [`MTLTexture`] smart pointer.
    #[inline]
    pub const fn retained_texture(&self) -> &Retained<MTLTexture> {
        &self.texture
    }

    /// Borrows the retained backing [`CfRef<CVMetalTexture>`].
    #[inline]
    pub const fn cv_texture(&self) -> &CfRef<CVMetalTexture> {
        &self.cv_texture
    }

    /// Returns `true` if the backing `CVMetalTexture` is vertically flipped.
    #[inline]
    pub fn is_flipped(&self) -> bool {
        self.cv_texture.is_flipped()
    }

    /// Consumes this guard and returns `(cv_texture, texture)`.
    ///
    /// Callers taking the separated handles must keep `cv_texture` retained
    /// until all GPU work referencing `texture` completes.
    #[inline]
    pub fn into_parts(self) -> (CfRef<CVMetalTexture>, Retained<MTLTexture>) {
        (self.cv_texture, self.texture)
    }
}

impl Deref for OwnedCVMetalTexture {
    type Target = MTLTexture;

    #[inline]
    fn deref(&self) -> &MTLTexture {
        &self.texture
    }
}

/// Returns the CoreFoundation runtime type ID for `CVMetalTexture`.
#[inline]
pub fn metal_texture_type_id() -> CFTypeID {
    CVMetalTexture::cf_type_id()
}

impl CVMetalTexture {
    /// Returns the CoreFoundation runtime type ID for `CVMetalTexture`.
    #[inline]
    pub fn cf_type_id() -> CFTypeID {
        // SAFETY: Always safe to call.
        unsafe { CVMetalTextureGetTypeID() }
    }

    /// Returns the underlying [`MTLTexture`] paired with a retained
    /// `CVMetalTexture` guard so `CVMetalTextureCacheFlush` cannot recycle it
    /// while the returned handle is alive (`CVMetalTextureGetTexture`).
    #[inline]
    pub fn texture(&self) -> Option<OwnedCVMetalTexture> {
        // SAFETY: `self` is a valid `CVMetalTexture`; returns an autoreleased/borrowed pointer.
        let raw = unsafe { CVMetalTextureGetTexture(ptr::from_ref(self)) };
        // SAFETY: Retains `raw` if non-null.
        let texture = unsafe { Retained::retain_raw(raw) }?;
        // SAFETY: `self` is a live `CVMetalTexture`; retain under the Get Rule so the
        // backing cache entry stays alive for as long as `OwnedCVMetalTexture` is held.
        let cv_texture = unsafe { CfRef::from_get_rule(ptr::from_ref(self)) }?;
        Some(OwnedCVMetalTexture {
            texture,
            cv_texture,
        })
    }

    /// Returns the retained underlying [`MTLTexture`] without also retaining
    /// `self` (`CVMetalTextureGetTexture`).
    ///
    /// # Safety
    ///
    /// Per Apple's `CoreVideo` documentation, the caller must keep `self` (the
    /// owning `CVMetalTexture`) retained for the entire lifetime that the
    /// returned `MTLTexture` is used by the CPU or GPU, before
    /// `CVMetalTextureCacheFlush` can recycle it. Prefer [`Self::texture`].
    #[inline]
    pub unsafe fn texture_unretained(&self) -> Option<Retained<MTLTexture>> {
        // SAFETY: `self` is a valid `CVMetalTexture`; caller retains `self` across GPU use.
        let raw = unsafe { CVMetalTextureGetTexture(ptr::from_ref(self)) };
        // SAFETY: Retains `raw` if non-null.
        unsafe { Retained::retain_raw(raw) }
    }

    /// Returns `true` if this `CVMetalTexture` is vertically flipped
    /// (`CVMetalTextureIsFlipped`).
    #[inline]
    pub fn is_flipped(&self) -> bool {
        // SAFETY: `self` is a valid `CVMetalTexture`.
        unsafe { CVMetalTextureIsFlipped(ptr::from_ref(self)) != 0 }
    }
}

impl CVMetalTextureCache {
    /// Returns the CoreFoundation runtime type ID for `CVMetalTextureCache`.
    #[inline]
    pub fn cf_type_id() -> CFTypeID {
        // SAFETY: Always safe to call.
        unsafe { CVMetalTextureCacheGetTypeID() }
    }

    /// Creates a new `CVMetalTextureCache` bound to `metal_device`
    /// (`CVMetalTextureCacheCreate`).
    ///
    /// # Safety
    ///
    /// If `cache_attributes` or `texture_attributes` are `Some`, their keys and
    /// values must match CoreVideo's `kCVMetalTextureCache*` /
    /// `kCVMetalTexture*` dictionary types.
    #[inline]
    pub unsafe fn create(
        metal_device: &MTLDevice,
        cache_attributes: Option<&CFDictionary>,
        texture_attributes: Option<&CFDictionary>,
    ) -> Result<CfRef<Self>, CVReturn> {
        let mut raw = ptr::null();
        // SAFETY: `metal_device` is valid; `raw` is a valid out-pointer; caller validates dicts.
        let status = unsafe {
            CVMetalTextureCacheCreate(
                kCFAllocatorDefault,
                opt_ptr(cache_attributes),
                ptr::from_ref(metal_device),
                opt_ptr(texture_attributes),
                &raw mut raw,
            )
        };
        if status != kCVReturnSuccess {
            return Err(status);
        }
        // SAFETY: `CVMetalTextureCacheCreate` succeeded, transferring `+1` ownership.
        unsafe { CfRef::from_create_rule(raw) }.ok_or(kCVReturnError)
    }

    /// Creates a `CVMetalTexture` wrapping a single plane of an IOSurface-backed
    /// `CVImageBuffer` (`CVMetalTextureCacheCreateTextureFromImage`).
    ///
    /// # Safety
    ///
    /// - `source_image` must be a valid IOSurface-backed `CVImageBuffer`.
    /// - `pixel_format`, `width`, `height`, and `plane_index` must match the
    ///   actual dimensions, plane count, and format of `source_image`.
    /// - If `texture_attributes` is `Some`, it must contain valid
    ///   `kCVMetalTexture*` keys and values.
    #[inline]
    pub unsafe fn create_texture_from_image(
        &self,
        source_image: &CVImageBuffer,
        texture_attributes: Option<&CFDictionary>,
        pixel_format: MTLPixelFormat,
        width: usize,
        height: usize,
        plane_index: usize,
    ) -> Result<CfRef<CVMetalTexture>, CVReturn> {
        let mut raw = ptr::null();
        // SAFETY: Forwarded from caller; `self` and `source_image` are valid.
        let status = unsafe {
            CVMetalTextureCacheCreateTextureFromImage(
                kCFAllocatorDefault,
                ptr::from_ref(self),
                ptr::from_ref(source_image),
                opt_ptr(texture_attributes),
                pixel_format,
                width,
                height,
                plane_index,
                &raw mut raw,
            )
        };
        if status != kCVReturnSuccess {
            return Err(status);
        }
        // SAFETY: `CVMetalTextureCacheCreateTextureFromImage` succeeded, transferring `+1` ownership.
        unsafe { CfRef::from_create_rule(raw) }.ok_or(kCVReturnError)
    }

    /// Releases unused cached textures (`CVMetalTextureCacheFlush`).
    #[inline]
    pub fn flush(&self, options: CVOptionFlags) {
        // SAFETY: `self` is a valid `CVMetalTextureCache`.
        unsafe { CVMetalTextureCacheFlush(ptr::from_ref(self), options) };
    }
}
