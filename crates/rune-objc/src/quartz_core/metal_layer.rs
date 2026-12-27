//! Objective-C wrappers for [`CAMetalLayer`] and [`CAMetalDrawable`].

#[cfg(feature = "core-graphics")]
use crate::cf::CfRef;
#[cfg(feature = "core-graphics")]
use crate::core_graphics::{CGColorSpace, CGColorSpaceRef};
use crate::macros::{opt_ptr, responds_to};
#[cfg(feature = "metal")]
use crate::metal::{MTLDevice, MTLPixelFormat, MTLTexture};
use crate::retained::Retained;
use crate::runtime::{BOOL, CGSize, NSUInteger, from_objc_bool, objc_bool};
use crate::{msg_send, sel};

use super::sys::{CAEDRMetadata, CAMetalDrawable, CAMetalLayer};

#[cfg(feature = "metal")]
#[inline]
fn is_supported_metal_layer_pixel_format(format: MTLPixelFormat) -> bool {
    if matches!(
        format,
        MTLPixelFormat::BGRA8Unorm
            | MTLPixelFormat::BGRA8Unorm_sRGB
            | MTLPixelFormat::RGBA16Float
            | MTLPixelFormat::RGB10A2Unorm
            | MTLPixelFormat::BGR10A2Unorm
    ) {
        return true;
    }
    #[cfg(any(
        target_os = "ios",
        target_os = "tvos",
        target_os = "visionos",
        all(target_os = "macos", target_arch = "aarch64"),
    ))]
    if matches!(
        format,
        MTLPixelFormat::BGRA10_XR
            | MTLPixelFormat::BGRA10_XR_sRGB
            | MTLPixelFormat::BGR10_XR
            | MTLPixelFormat::BGR10_XR_sRGB
    ) {
        return true;
    }
    false
}

impl CAMetalLayer {
    /// Returns the assigned Metal device, if set (requires `metal`).
    #[cfg(feature = "metal")]
    #[inline]
    pub fn device(&self) -> Option<Retained<MTLDevice>> {
        // SAFETY: `self` is a valid `CAMetalLayer`.
        let raw: *mut MTLDevice = unsafe { msg_send![self.as_objc_ptr(), device] };
        // SAFETY: Retains `raw` if non-null.
        unsafe { Retained::retain_raw(raw) }
    }

    /// Assigns the Metal device (requires `metal`).
    #[cfg(feature = "metal")]
    #[inline]
    pub fn set_device(&self, device: Option<&MTLDevice>) {
        // SAFETY: `self` is valid; `device` is null or a valid `MTLDevice`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setDevice: opt_ptr(device)];
        }
    }

    /// Returns the preferred Metal device for this layer's display, if any (requires `metal`).
    #[cfg(feature = "metal")]
    #[inline]
    pub fn preferred_device(&self) -> Option<Retained<MTLDevice>> {
        // SAFETY: `self` is a valid `CAMetalLayer`.
        let raw: *mut MTLDevice = unsafe { msg_send![self.as_objc_ptr(), preferredDevice] };
        // SAFETY: Retains `raw` if non-null.
        unsafe { Retained::retain_raw(raw) }
    }

    /// Returns the layer's Metal pixel format (requires `metal`).
    #[cfg(feature = "metal")]
    #[inline]
    pub fn pixel_format(&self) -> MTLPixelFormat {
        // SAFETY: `self` is a valid `CAMetalLayer`.
        unsafe { msg_send![self.as_objc_ptr(), pixelFormat] }
    }

    /// Sets the layer's Metal pixel format (requires `metal`).
    ///
    /// Returns `false` without mutating the layer if `format` is not one of
    /// QuartzCore's supported `CAMetalLayer` drawable formats (avoiding
    /// `CAMetalLayerInvalid`).
    #[cfg(feature = "metal")]
    #[inline]
    pub fn set_pixel_format(&self, format: MTLPixelFormat) -> bool {
        if !is_supported_metal_layer_pixel_format(format) {
            return false;
        }
        // SAFETY: `self` is a valid `CAMetalLayer` and `format` is a supported drawable format.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setPixelFormat: format];
        }
        true
    }

    /// Returns whether drawable textures are restricted to render-target attachment use.
    #[inline]
    pub fn framebuffer_only(&self) -> bool {
        // SAFETY: `self` is a valid `CAMetalLayer`.
        let v: BOOL = unsafe { msg_send![self.as_objc_ptr(), framebufferOnly] };
        from_objc_bool(v)
    }

    /// Sets `framebufferOnly`.
    #[inline]
    pub fn set_framebuffer_only(&self, flag: bool) {
        // SAFETY: `self` is a valid `CAMetalLayer`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setFramebufferOnly: objc_bool(flag)];
        }
    }

    /// Returns the drawable size in pixels.
    #[inline]
    pub fn drawable_size(&self) -> CGSize {
        // SAFETY: `self` is a valid `CAMetalLayer`.
        unsafe { msg_send![self.as_objc_ptr(), drawableSize] }
    }

    /// Sets the drawable size in pixels.
    #[inline]
    pub fn set_drawable_size(&self, size: CGSize) {
        // SAFETY: `self` is a valid `CAMetalLayer`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setDrawableSize: size];
        }
    }

    /// Acquires and retains the next available drawable, or `None` on timeout/failure.
    #[inline]
    pub fn next_drawable(&self) -> Option<Retained<CAMetalDrawable>> {
        // SAFETY: `self` is a valid `CAMetalLayer`; `nextDrawable` returns an autoreleased drawable.
        let raw: *mut CAMetalDrawable = unsafe { msg_send![self.as_objc_ptr(), nextDrawable] };
        // SAFETY: Retains `raw` if non-null.
        unsafe { Retained::retain_raw(raw) }
    }

    /// Returns `maximumDrawableCount`.
    #[inline]
    pub fn maximum_drawable_count(&self) -> NSUInteger {
        // SAFETY: `self` is a valid `CAMetalLayer`.
        unsafe { msg_send![self.as_objc_ptr(), maximumDrawableCount] }
    }

    /// Sets `maximumDrawableCount`, clamped to QuartzCore's valid range `2..=3`.
    #[inline]
    pub fn set_maximum_drawable_count(&self, count: NSUInteger) {
        let count = count.clamp(2, 3);
        // SAFETY: `self` is a valid `CAMetalLayer` and `count` is in `2..=3`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setMaximumDrawableCount: count];
        }
    }

    /// Returns `presentsWithTransaction`.
    #[inline]
    pub fn presents_with_transaction(&self) -> bool {
        // SAFETY: `self` is a valid `CAMetalLayer`.
        let v: BOOL = unsafe { msg_send![self.as_objc_ptr(), presentsWithTransaction] };
        from_objc_bool(v)
    }

    /// Sets `presentsWithTransaction`.
    #[inline]
    pub fn set_presents_with_transaction(&self, flag: bool) {
        // SAFETY: `self` is a valid `CAMetalLayer`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setPresentsWithTransaction: objc_bool(flag)];
        }
    }

    /// Returns the retained color space, if set (requires `core-graphics`).
    #[cfg(feature = "core-graphics")]
    #[inline]
    pub fn colorspace(&self) -> Option<CfRef<CGColorSpace>> {
        // SAFETY: `self` is a valid `CAMetalLayer`; `colorspace` returns a borrowed `CGColorSpaceRef`.
        let raw: CGColorSpaceRef = unsafe { msg_send![self.as_objc_ptr(), colorspace] };
        // SAFETY: Retains `raw` under the Get Rule if non-null.
        unsafe { CfRef::from_get_rule(raw) }
    }

    /// Sets `colorspace` (or clears it when `None`; requires `core-graphics`).
    #[cfg(feature = "core-graphics")]
    #[inline]
    pub fn set_colorspace(&self, space: Option<&CGColorSpace>) {
        // SAFETY: `self` is valid; `space` is null or a valid `CGColorSpaceRef`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setColorspace: opt_ptr(space)];
        }
    }

    /// Returns `wantsExtendedDynamicRangeContent` (macOS 10.11+ / iOS 16+;
    /// returns `false` when the selector is unavailable).
    #[inline]
    pub fn wants_extended_dynamic_range_content(&self) -> bool {
        let obj = self.as_objc_ptr();
        // SAFETY: `self` is a valid `CAMetalLayer`.
        if !unsafe { responds_to(obj, sel!(wantsExtendedDynamicRangeContent)) } {
            return false;
        }
        // SAFETY: Verified above that `obj` responds to `wantsExtendedDynamicRangeContent`.
        let v: BOOL = unsafe { msg_send![obj, wantsExtendedDynamicRangeContent] };
        from_objc_bool(v)
    }

    /// Sets `wantsExtendedDynamicRangeContent` (macOS 10.11+ / iOS 16+;
    /// no-op when the selector is unavailable).
    #[inline]
    pub fn set_wants_extended_dynamic_range_content(&self, flag: bool) {
        let obj = self.as_objc_ptr();
        // SAFETY: `self` is a valid `CAMetalLayer`.
        if !unsafe { responds_to(obj, sel!(setWantsExtendedDynamicRangeContent:)) } {
            return;
        }
        // SAFETY: Verified above that `obj` responds to `setWantsExtendedDynamicRangeContent:`.
        unsafe {
            let (): () = msg_send![obj, setWantsExtendedDynamicRangeContent: objc_bool(flag)];
        }
    }

    /// Returns the retained `EDRMetadata`, if set (macOS 10.15+ / iOS 16+;
    /// returns `None` when the selector is unavailable).
    #[inline]
    pub fn edr_metadata(&self) -> Option<Retained<CAEDRMetadata>> {
        let obj = self.as_objc_ptr();
        // SAFETY: `self` is a valid `CAMetalLayer`.
        if !unsafe { responds_to(obj, sel!(EDRMetadata)) } {
            return None;
        }
        // SAFETY: Verified above that `obj` responds to `EDRMetadata`.
        let raw: *mut CAEDRMetadata = unsafe { msg_send![obj, EDRMetadata] };
        // SAFETY: Retains `raw` if non-null.
        unsafe { Retained::retain_raw(raw) }
    }

    /// Sets `EDRMetadata` or clears it when `None` (macOS 10.15+ / iOS 16+;
    /// no-op when the selector is unavailable).
    #[inline]
    pub fn set_edr_metadata(&self, metadata: Option<&CAEDRMetadata>) {
        let obj = self.as_objc_ptr();
        // SAFETY: `self` is a valid `CAMetalLayer`.
        if !unsafe { responds_to(obj, sel!(setEDRMetadata:)) } {
            return;
        }
        // SAFETY: Verified above that `obj` responds to `setEDRMetadata:`;
        // `metadata` is null or a valid `CAEDRMetadata`.
        unsafe {
            let (): () = msg_send![obj, setEDRMetadata: opt_ptr(metadata)];
        }
    }

    /// Returns `displaySyncEnabled` (macOS only).
    #[cfg(target_os = "macos")]
    #[inline]
    pub fn display_sync_enabled(&self) -> bool {
        // SAFETY: `self` is a valid `CAMetalLayer` on macOS.
        let v: BOOL = unsafe { msg_send![self.as_objc_ptr(), displaySyncEnabled] };
        from_objc_bool(v)
    }

    /// Sets `displaySyncEnabled` (macOS only).
    #[cfg(target_os = "macos")]
    #[inline]
    pub fn set_display_sync_enabled(&self, enabled: bool) {
        // SAFETY: `self` is a valid `CAMetalLayer` on macOS.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setDisplaySyncEnabled: objc_bool(enabled)];
        }
    }

    /// Returns `allowsNextDrawableTimeout`.
    #[inline]
    pub fn allows_next_drawable_timeout(&self) -> bool {
        // SAFETY: `self` is a valid `CAMetalLayer`.
        let v: BOOL = unsafe { msg_send![self.as_objc_ptr(), allowsNextDrawableTimeout] };
        from_objc_bool(v)
    }

    /// Sets `allowsNextDrawableTimeout`.
    #[inline]
    pub fn set_allows_next_drawable_timeout(&self, allowed: bool) {
        // SAFETY: `self` is a valid `CAMetalLayer`.
        unsafe {
            let (): () =
                msg_send![self.as_objc_ptr(), setAllowsNextDrawableTimeout: objc_bool(allowed)];
        }
    }
}

impl CAMetalDrawable {
    /// Returns the retained backing [`MTLTexture`] (requires `metal`).
    #[cfg(feature = "metal")]
    #[inline]
    pub fn texture(&self) -> Retained<MTLTexture> {
        // SAFETY: `self` is a valid `CAMetalDrawable`.
        let raw: *mut MTLTexture = unsafe { msg_send![self.as_objc_ptr(), texture] };
        // SAFETY: Retains the non-null drawable texture.
        unsafe { Retained::retain_raw(raw) }.expect("CAMetalDrawable.texture returned NULL")
    }

    /// Returns the retained owning [`CAMetalLayer`].
    #[inline]
    pub fn layer(&self) -> Retained<CAMetalLayer> {
        // SAFETY: `self` is a valid `CAMetalDrawable`.
        let raw: *mut CAMetalLayer = unsafe { msg_send![self.as_objc_ptr(), layer] };
        // SAFETY: Retains the non-null owning layer.
        unsafe { Retained::retain_raw(raw) }.expect("CAMetalDrawable.layer returned NULL")
    }
}
