//! Objective-C wrappers for [`NSImage`], [`NSImageRep`], [`NSBitmapImageRep`],
//! and [`NSGraphicsContext`].

use core::ffi::c_uchar;
#[cfg(feature = "core-graphics")]
use core::ptr;

#[cfg(feature = "core-graphics")]
use crate::cf::CfRef;
use crate::cf::NSString;
#[cfg(feature = "core-graphics")]
use crate::core_graphics::{CGContext, CGContextRef, CGImage};
#[cfg(feature = "foundation")]
use crate::foundation::{NSData, NSEdgeInsets};
use crate::macros::opt_ptr;
use crate::retained::Retained;
use crate::runtime::{AnyObject, BOOL, NSInteger, NSRect, NSSize, from_objc_bool, objc_bool};
use crate::{class, msg_send};

use super::enums::NSImageResizingMode;
use super::flags::NSBitmapFormat;
use super::sys::{NSBitmapImageRep, NSColorSpace, NSGraphicsContext, NSImage, NSImageRep};

impl NSImage {
    /// Creates an empty `NSImage` with logical size `size` (`initWithSize:`).
    #[inline]
    pub fn with_size(size: NSSize) -> Retained<Self> {
        let cls = class!(NSImage);
        // SAFETY: `alloc` + `initWithSize:` returns a `+1` instance.
        let raw: *mut Self = unsafe {
            let alloc: *mut AnyObject = msg_send![cls, alloc];
            msg_send![alloc, initWithSize: size]
        };
        // SAFETY: `raw` is `+1` retained per the `init` method family.
        unsafe { Retained::from_retained(raw) }.expect("NSImage.initWithSize: failed")
    }

    /// Creates an `NSImage` decoded from `data` (`initWithData:`).
    #[cfg(feature = "foundation")]
    #[inline]
    pub fn with_data(data: &NSData) -> Option<Retained<Self>> {
        let cls = class!(NSImage);
        // SAFETY: `alloc` + `initWithData:` returns `+1` or null.
        let raw: *mut Self = unsafe {
            let alloc: *mut AnyObject = msg_send![cls, alloc];
            msg_send![alloc, initWithData: data.as_ptr()]
        };
        // SAFETY: `raw` is `+1` retained per the `init` method family when non-null.
        unsafe { Retained::from_retained(raw) }
    }

    /// Creates an `NSImage` lazily referencing `file_name` (`initByReferencingFile:`).
    #[inline]
    pub fn by_referencing_file(file_name: &NSString) -> Option<Retained<Self>> {
        let cls = class!(NSImage);
        // SAFETY: `alloc` + `initByReferencingFile:` returns `+1` or null.
        let raw: *mut Self = unsafe {
            let alloc: *mut AnyObject = msg_send![cls, alloc];
            msg_send![alloc, initByReferencingFile: file_name.as_objc_ptr()]
        };
        // SAFETY: `raw` is `+1` retained per the `init` method family when non-null.
        unsafe { Retained::from_retained(raw) }
    }

    /// Creates an `NSImage` wrapping `cg_image` with logical size `size`.
    #[cfg(feature = "core-graphics")]
    #[inline]
    pub fn with_cg_image(cg_image: &CGImage, size: NSSize) -> Retained<Self> {
        let cls = class!(NSImage);
        // SAFETY: `alloc` + `initWithCGImage:size:` returns a `+1` instance.
        let raw: *mut Self = unsafe {
            let alloc: *mut AnyObject = msg_send![cls, alloc];
            msg_send![alloc, initWithCGImage: ptr::from_ref(cg_image), size: size]
        };
        // SAFETY: `raw` is `+1` retained per the `init` method family.
        unsafe { Retained::from_retained(raw) }.expect("NSImage.initWithCGImage:size: failed")
    }

    /// Returns the image's logical size.
    #[inline]
    pub fn size(&self) -> NSSize {
        // SAFETY: `self` is a valid `NSImage`.
        unsafe { msg_send![self.as_objc_ptr(), size] }
    }

    /// Sets whether the image is treated as a monochrome template (`setTemplate:`).
    #[inline]
    pub fn set_template(&self, is_template: bool) {
        // SAFETY: `self` is a valid `NSImage`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setTemplate: objc_bool(is_template)];
        }
    }

    /// Returns `true` if the image is a template image (`isTemplate`).
    #[inline]
    pub fn is_template(&self) -> bool {
        // SAFETY: `self` is a valid `NSImage`.
        let ok: BOOL = unsafe { msg_send![self.as_objc_ptr(), isTemplate] };
        from_objc_bool(ok)
    }

    /// Returns the image's cap-inset resizing mode (`resizingMode`).
    #[inline]
    pub fn resizing_mode(&self) -> NSImageResizingMode {
        // SAFETY: `self` is a valid `NSImage`.
        unsafe { msg_send![self.as_objc_ptr(), resizingMode] }
    }

    /// Sets the image's cap-inset resizing mode (`setResizingMode:`).
    #[inline]
    pub fn set_resizing_mode(&self, mode: NSImageResizingMode) {
        // SAFETY: `self` is a valid `NSImage`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setResizingMode: mode];
        }
    }

    /// Returns the image's cap insets (`capInsets`).
    #[cfg(feature = "foundation")]
    #[inline]
    pub fn cap_insets(&self) -> NSEdgeInsets {
        // SAFETY: `self` is a valid `NSImage`.
        unsafe { msg_send![self.as_objc_ptr(), capInsets] }
    }

    /// Sets the image's cap insets (`setCapInsets:`).
    #[cfg(feature = "foundation")]
    #[inline]
    pub fn set_cap_insets(&self, insets: NSEdgeInsets) {
        // SAFETY: `self` is a valid `NSImage`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setCapInsets: insets];
        }
    }

    /// Attaches an `NSImageRep` to this image (`addRepresentation:`).
    #[inline]
    pub fn add_representation(&self, rep: &NSImageRep) {
        // SAFETY: Both `self` and `rep` are valid.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), addRepresentation: rep.as_ptr()];
        }
    }

    /// Draws the image into `rect` in the current graphics context (`drawInRect:`).
    #[inline]
    pub fn draw_in_rect(&self, rect: NSRect) {
        // SAFETY: `self` is a valid `NSImage`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), drawInRect: rect];
        }
    }
}

impl NSImageRep {
    /// Returns the representation's width in pixels (`pixelsWide`).
    #[inline]
    pub fn pixels_wide(&self) -> NSInteger {
        // SAFETY: `self` is a valid `NSImageRep`.
        unsafe { msg_send![self.as_objc_ptr(), pixelsWide] }
    }

    /// Returns the representation's height in pixels (`pixelsHigh`).
    #[inline]
    pub fn pixels_high(&self) -> NSInteger {
        // SAFETY: `self` is a valid `NSImageRep`.
        unsafe { msg_send![self.as_objc_ptr(), pixelsHigh] }
    }
}

impl NSBitmapImageRep {
    /// Decodes a bitmap image representation from `data` (`+[NSBitmapImageRep imageRepWithData:]`).
    #[cfg(feature = "foundation")]
    #[inline]
    pub fn with_data(data: &NSData) -> Option<Retained<Self>> {
        let cls = class!(NSBitmapImageRep);
        // SAFETY: `data` is a valid `NSData`.
        let raw: *mut Self = unsafe { msg_send![cls, imageRepWithData: data.as_ptr()] };
        // SAFETY: Retains `raw` if non-null.
        unsafe { Retained::retain_raw(raw) }
    }

    /// Creates a bitmap representation from optional caller-owned `planes`
    /// (passing null asks AppKit to allocate the backing buffer).
    ///
    /// # Safety
    ///
    /// If `planes` is non-null, it and every plane buffer it references must
    /// satisfy AppKit's layout for the given dimensions, stride, and format,
    /// and remain valid for as long as the returned `NSBitmapImageRep` (or any
    /// image holding it) reads or writes the pixel data.
    #[inline]
    pub unsafe fn with_bitmap_data_planes(
        planes: *mut *mut c_uchar,
        width: NSInteger,
        height: NSInteger,
        bits_per_sample: NSInteger,
        samples_per_pixel: NSInteger,
        has_alpha: bool,
        is_planar: bool,
        color_space_name: &NSString,
        bytes_per_row: NSInteger,
        bits_per_pixel: NSInteger,
    ) -> Option<Retained<Self>> {
        let cls = class!(NSBitmapImageRep);
        // SAFETY: `alloc` + 10-arg `initWithBitmapDataPlanes:...` returns `+1` or null.
        let raw: *mut Self = unsafe {
            let alloc: *mut AnyObject = msg_send![cls, alloc];
            msg_send![
                alloc,
                initWithBitmapDataPlanes: planes,
                pixelsWide: width,
                pixelsHigh: height,
                bitsPerSample: bits_per_sample,
                samplesPerPixel: samples_per_pixel,
                hasAlpha: objc_bool(has_alpha),
                isPlanar: objc_bool(is_planar),
                colorSpaceName: color_space_name.as_objc_ptr(),
                bytesPerRow: bytes_per_row,
                bitsPerPixel: bits_per_pixel
            ]
        };
        // SAFETY: `raw` is `+1` retained per the `init` method family when non-null.
        unsafe { Retained::from_retained(raw) }
    }

    /// Same as [`Self::with_bitmap_data_planes`] with an explicit [`NSBitmapFormat`].
    ///
    /// # Safety
    ///
    /// Same backing-memory validity contract as [`Self::with_bitmap_data_planes`].
    #[inline]
    pub unsafe fn with_bitmap_data_planes_format(
        planes: *mut *mut c_uchar,
        width: NSInteger,
        height: NSInteger,
        bits_per_sample: NSInteger,
        samples_per_pixel: NSInteger,
        has_alpha: bool,
        is_planar: bool,
        color_space_name: &NSString,
        bitmap_format: NSBitmapFormat,
        bytes_per_row: NSInteger,
        bits_per_pixel: NSInteger,
    ) -> Option<Retained<Self>> {
        let cls = class!(NSBitmapImageRep);
        // SAFETY: `alloc` + 11-arg `initWithBitmapDataPlanes:...` returns `+1` or null.
        let raw: *mut Self = unsafe {
            let alloc: *mut AnyObject = msg_send![cls, alloc];
            msg_send![
                alloc,
                initWithBitmapDataPlanes: planes,
                pixelsWide: width,
                pixelsHigh: height,
                bitsPerSample: bits_per_sample,
                samplesPerPixel: samples_per_pixel,
                hasAlpha: objc_bool(has_alpha),
                isPlanar: objc_bool(is_planar),
                colorSpaceName: color_space_name.as_objc_ptr(),
                bitmapFormat: bitmap_format,
                bytesPerRow: bytes_per_row,
                bitsPerPixel: bits_per_pixel
            ]
        };
        // SAFETY: `raw` is `+1` retained per the `init` method family when non-null.
        unsafe { Retained::from_retained(raw) }
    }

    /// Returns a raw pointer to the first bitmap plane (`bitmapData`).
    #[inline]
    pub fn bitmap_data(&self) -> *mut c_uchar {
        // SAFETY: `self` is a valid `NSBitmapImageRep`.
        unsafe { msg_send![self.as_objc_ptr(), bitmapData] }
    }

    /// Encodes the bitmap representation as TIFF data (`TIFFRepresentation`).
    #[cfg(feature = "foundation")]
    #[inline]
    pub fn tiff_representation(&self) -> Option<Retained<NSData>> {
        // SAFETY: `self` is a valid `NSBitmapImageRep`.
        let raw: *mut NSData = unsafe { msg_send![self.as_objc_ptr(), TIFFRepresentation] };
        // SAFETY: Retains `raw` if non-null.
        unsafe { Retained::retain_raw(raw) }
    }

    /// Returns a representation retagged with `new_space` without converting pixels.
    #[inline]
    pub fn by_retagging_with_color_space(
        &self,
        new_space: &NSColorSpace,
    ) -> Option<Retained<Self>> {
        // SAFETY: Both `self` and `new_space` are valid.
        let raw: *mut Self = unsafe {
            msg_send![
                self.as_objc_ptr(),
                bitmapImageRepByRetaggingWithColorSpace: new_space.as_ptr()
            ]
        };
        // SAFETY: Retains `raw` if non-null.
        unsafe { Retained::retain_raw(raw) }
    }
}

impl NSGraphicsContext {
    /// Creates a graphics context targeting `bitmap_rep`.
    #[inline]
    pub fn with_bitmap_image_rep(bitmap_rep: &NSBitmapImageRep) -> Option<Retained<Self>> {
        let cls = class!(NSGraphicsContext);
        // SAFETY: `bitmap_rep` is a valid `NSBitmapImageRep`.
        let raw: *mut Self =
            unsafe { msg_send![cls, graphicsContextWithBitmapImageRep: bitmap_rep.as_ptr()] };
        // SAFETY: Retains `raw` if non-null.
        unsafe { Retained::retain_raw(raw) }
    }

    /// Sets (or clears when `None`) the current thread's graphics context.
    #[inline]
    pub fn set_current_context(context: Option<&Self>) {
        let cls = class!(NSGraphicsContext);
        // SAFETY: `context` is null or valid.
        unsafe {
            let (): () = msg_send![cls, setCurrentContext: opt_ptr(context)];
        }
    }

    /// Pushes the current graphics state (`+[NSGraphicsContext saveGraphicsState]`).
    #[inline]
    pub fn save_graphics_state() {
        let cls = class!(NSGraphicsContext);
        // SAFETY: Standard `NSGraphicsContext` class method.
        unsafe {
            let (): () = msg_send![cls, saveGraphicsState];
        }
    }

    /// Pops the saved graphics state (`+[NSGraphicsContext restoreGraphicsState]`).
    #[inline]
    pub fn restore_graphics_state() {
        let cls = class!(NSGraphicsContext);
        // SAFETY: Standard `NSGraphicsContext` class method.
        unsafe {
            let (): () = msg_send![cls, restoreGraphicsState];
        }
    }

    /// Flushes buffered drawing operations (`flushGraphics`).
    #[inline]
    pub fn flush_graphics(&self) {
        // SAFETY: `self` is a valid `NSGraphicsContext`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), flushGraphics];
        }
    }

    /// Returns the underlying `CGContext` (`CGContext`).
    #[cfg(feature = "core-graphics")]
    #[inline]
    pub fn cg_context(&self) -> CfRef<CGContext> {
        // SAFETY: `self` is a valid `NSGraphicsContext`.
        let raw: CGContextRef = unsafe { msg_send![self.as_objc_ptr(), CGContext] };
        // SAFETY: `raw` follows the Get Rule and is retained here.
        unsafe { CfRef::from_get_rule(raw) }.expect("NSGraphicsContext.CGContext returned NULL")
    }
}
