//! Objective-C wrappers for [`NSFont`], [`NSColor`], and [`NSColorSpace`].

#[cfg(feature = "foundation")]
use core::ptr;

#[cfg(any(feature = "core-graphics", feature = "core-text"))]
use crate::cf::CfRef;
#[cfg(feature = "foundation")]
use crate::cf::NSString;
#[cfg(feature = "core-graphics")]
use crate::core_graphics::{CGColor, CGColorRef, CGColorSpace, CGColorSpaceRef};
#[cfg(feature = "core-text")]
use crate::core_text::CTFont;
#[cfg(feature = "foundation")]
use crate::foundation::NSDictionary;
use crate::macros::responds_to;
use crate::retained::Retained;
#[cfg(feature = "foundation")]
use crate::runtime::AnyObject;
use crate::runtime::{CGFloat, NSInteger};
use crate::{class, msg_send, sel};

use super::enums::NSColorType;
use super::sys::{NSColor, NSColorSpace, NSFont};
use super::types::NSFontWeight;

impl NSFont {
    /// Returns the standard system font at `size` points.
    #[inline]
    pub fn system_font_of_size(size: CGFloat) -> Retained<Self> {
        let cls = class!(NSFont);
        // SAFETY: Standard `NSFont` class getter.
        let raw: *mut Self = unsafe { msg_send![cls, systemFontOfSize: size] };
        // SAFETY: Retains the returned font.
        unsafe { Retained::retain_raw(raw) }.expect("+[NSFont systemFontOfSize:] returned NULL")
    }

    /// Returns the system font at `size` points and `weight`.
    #[inline]
    pub fn system_font_of_size_weight(size: CGFloat, weight: NSFontWeight) -> Retained<Self> {
        let cls = class!(NSFont);
        // SAFETY: Standard `NSFont` class getter.
        let raw: *mut Self = unsafe { msg_send![cls, systemFontOfSize: size, weight: weight] };
        // SAFETY: Retains the returned font.
        unsafe { Retained::retain_raw(raw) }
            .expect("+[NSFont systemFontOfSize:weight:] returned NULL")
    }

    /// Returns the system font with monospaced digits at `size` points and `weight`.
    #[inline]
    pub fn monospaced_digit_system_font_of_size_weight(
        size: CGFloat,
        weight: NSFontWeight,
    ) -> Retained<Self> {
        let cls = class!(NSFont);
        // SAFETY: Standard `NSFont` class getter.
        let raw: *mut Self =
            unsafe { msg_send![cls, monospacedDigitSystemFontOfSize: size, weight: weight] };
        // SAFETY: Retains the returned font.
        unsafe { Retained::retain_raw(raw) }
            .expect("+[NSFont monospacedDigitSystemFontOfSize:weight:] returned NULL")
    }

    /// Returns the menu-bar font at `size` points (`0.0` for default).
    #[inline]
    pub fn menu_bar_font_of_size(size: CGFloat) -> Retained<Self> {
        let cls = class!(NSFont);
        // SAFETY: Standard `NSFont` class getter.
        let raw: *mut Self = unsafe { msg_send![cls, menuBarFontOfSize: size] };
        // SAFETY: Retains the returned font.
        unsafe { Retained::retain_raw(raw) }.expect("+[NSFont menuBarFontOfSize:] returned NULL")
    }

    /// Returns the preferred Dynamic Type font for `style` and `options`
    /// (macOS 11+; `None` if unavailable).
    ///
    /// # Safety
    ///
    /// `options` keys must be `NSFontTextStyleOptionKey` strings and values
    /// must match AppKit's expected option value types.
    #[cfg(feature = "foundation")]
    #[inline]
    pub unsafe fn preferred_font_for_text_style(
        style: &NSString,
        options: &NSDictionary,
    ) -> Option<Retained<Self>> {
        let cls = class!(NSFont);
        let cls_obj = ptr::from_ref(cls).cast_mut().cast::<AnyObject>();
        // SAFETY: `NSFont` is a loaded AppKit class.
        if !unsafe { responds_to(cls_obj, sel!(preferredFontForTextStyle:options:)) } {
            return None;
        }
        // SAFETY: Verified above that `NSFont` responds to `preferredFontForTextStyle:options:`.
        let raw: *mut Self = unsafe {
            msg_send![
                cls,
                preferredFontForTextStyle: style.as_objc_ptr(),
                options: options.as_ptr()
            ]
        };
        // SAFETY: Retains `raw` if non-null.
        unsafe { Retained::retain_raw(raw) }
    }

    /// Returns the default system font point size.
    #[inline]
    pub fn system_font_size() -> CGFloat {
        let cls = class!(NSFont);
        // SAFETY: Standard `NSFont` class getter.
        unsafe { msg_send![cls, systemFontSize] }
    }

    /// Returns the default small system font point size.
    #[inline]
    pub fn small_system_font_size() -> CGFloat {
        let cls = class!(NSFont);
        // SAFETY: Standard `NSFont` class getter.
        unsafe { msg_send![cls, smallSystemFontSize] }
    }

    /// Returns this font's point size.
    #[inline]
    pub fn point_size(&self) -> CGFloat {
        // SAFETY: `self` is a valid `NSFont`.
        unsafe { msg_send![self.as_objc_ptr(), pointSize] }
    }

    /// Returns a retained `CTFont` handle via AppKit/CoreText toll-free bridging.
    #[cfg(feature = "core-text")]
    #[inline]
    pub fn to_ct_font(&self) -> CfRef<CTFont> {
        let raw = self.as_objc_ptr().cast_const().cast::<CTFont>();
        // SAFETY: `NSFont` is toll-free bridged with `CTFontRef` on macOS.
        unsafe { CfRef::from_get_rule(raw) }.expect("NSFont pointer was unexpectedly NULL")
    }
}

impl NSColor {
    /// Returns the fully transparent color (`+[NSColor clearColor]`).
    #[inline]
    pub fn clear_color() -> Retained<Self> {
        let cls = class!(NSColor);
        // SAFETY: Standard `NSColor` class getter.
        let raw: *mut Self = unsafe { msg_send![cls, clearColor] };
        // SAFETY: Retains the returned color.
        unsafe { Retained::retain_raw(raw) }.expect("+[NSColor clearColor] returned NULL")
    }

    /// Returns the standard window background color (`+[NSColor windowBackgroundColor]`).
    #[inline]
    pub fn window_background_color() -> Retained<Self> {
        let cls = class!(NSColor);
        // SAFETY: Standard `NSColor` class getter.
        let raw: *mut Self = unsafe { msg_send![cls, windowBackgroundColor] };
        // SAFETY: Retains the returned color.
        unsafe { Retained::retain_raw(raw) }
            .expect("+[NSColor windowBackgroundColor] returned NULL")
    }

    /// Returns the standard label text color (`+[NSColor labelColor]`).
    #[inline]
    pub fn label_color() -> Retained<Self> {
        let cls = class!(NSColor);
        // SAFETY: Standard `NSColor` class getter.
        let raw: *mut Self = unsafe { msg_send![cls, labelColor] };
        // SAFETY: Retains the returned color.
        unsafe { Retained::retain_raw(raw) }.expect("+[NSColor labelColor] returned NULL")
    }

    /// Creates a color in the sRGB color space.
    #[inline]
    pub fn with_srgb(
        red: CGFloat,
        green: CGFloat,
        blue: CGFloat,
        alpha: CGFloat,
    ) -> Retained<Self> {
        let cls = class!(NSColor);
        // SAFETY: Standard `NSColor` factory method.
        let raw: *mut Self = unsafe {
            msg_send![
                cls,
                colorWithSRGBRed: red,
                green: green,
                blue: blue,
                alpha: alpha
            ]
        };
        // SAFETY: Retains the returned color.
        unsafe { Retained::retain_raw(raw) }
            .expect("+[NSColor colorWithSRGBRed:green:blue:alpha:] returned NULL")
    }

    /// Creates a color in the device RGB color space.
    #[inline]
    pub fn with_device_rgb(
        red: CGFloat,
        green: CGFloat,
        blue: CGFloat,
        alpha: CGFloat,
    ) -> Retained<Self> {
        let cls = class!(NSColor);
        // SAFETY: Standard `NSColor` factory method.
        let raw: *mut Self = unsafe {
            msg_send![
                cls,
                colorWithDeviceRed: red,
                green: green,
                blue: blue,
                alpha: alpha
            ]
        };
        // SAFETY: Retains the returned color.
        unsafe { Retained::retain_raw(raw) }
            .expect("+[NSColor colorWithDeviceRed:green:blue:alpha:] returned NULL")
    }

    /// Creates a color in `space` from raw `components` (`colorWithColorSpace:components:count:`).
    ///
    /// # Safety
    ///
    /// `components.len()` must match `space`'s color component count plus one
    /// (for alpha); passing fewer elements causes AppKit to read out of bounds.
    #[inline]
    pub unsafe fn with_color_space_components(
        space: &NSColorSpace,
        components: &[CGFloat],
    ) -> Retained<Self> {
        let cls = class!(NSColor);
        let count = NSInteger::try_from(components.len()).expect("component count overflow");
        // SAFETY: Forwarded from caller.
        let raw: *mut Self = unsafe {
            msg_send![
                cls,
                colorWithColorSpace: space.as_ptr(),
                components: components.as_ptr(),
                count: count
            ]
        };
        // SAFETY: Retains the returned color.
        unsafe { Retained::retain_raw(raw) }
            .expect("+[NSColor colorWithColorSpace:components:count:] returned NULL")
    }

    /// Returns the color's representation kind (`type`, macOS 10.13+; `None` if unavailable).
    #[inline]
    pub fn color_type(&self) -> Option<NSColorType> {
        let obj = self.as_objc_ptr();
        // SAFETY: `self` is a valid `NSColor`.
        if !unsafe { responds_to(obj, sel!(type)) } {
            return None;
        }
        // SAFETY: Verified above that `self` responds to `type`.
        Some(unsafe { msg_send![obj, type] })
    }

    /// Returns the color's `NSColorSpace` (`colorSpace`), or `None` if the color
    /// is not component-based (for example, a catalog or pattern color such as
    /// [`Self::label_color`] or [`Self::window_background_color`]).
    #[inline]
    pub fn color_space(&self) -> Option<Retained<NSColorSpace>> {
        if self.color_type() != Some(NSColorType::ComponentBased) {
            return None;
        }
        // SAFETY: `self` is a valid component-based `NSColor`, so `colorSpace`
        // does not raise `NSInvalidArgumentException`.
        let raw: *mut NSColorSpace = unsafe { msg_send![self.as_objc_ptr(), colorSpace] };
        // SAFETY: Retains the returned color space if non-null.
        unsafe { Retained::retain_raw(raw) }
    }

    /// Returns a retained `CGColor` equivalent (`CGColor`).
    #[cfg(feature = "core-graphics")]
    #[inline]
    pub fn cg_color(&self) -> CfRef<CGColor> {
        // SAFETY: `self` is a valid `NSColor`.
        let raw: CGColorRef = unsafe { msg_send![self.as_objc_ptr(), CGColor] };
        // SAFETY: `raw` follows the Get Rule and is retained here.
        unsafe { CfRef::from_get_rule(raw) }.expect("NSColor.CGColor returned NULL")
    }
}

impl NSColorSpace {
    /// Returns the sRGB color space (`+[NSColorSpace sRGBColorSpace]`).
    #[inline]
    pub fn srgb() -> Retained<Self> {
        let cls = class!(NSColorSpace);
        // SAFETY: Standard `NSColorSpace` singleton getter.
        let raw: *mut Self = unsafe { msg_send![cls, sRGBColorSpace] };
        // SAFETY: Retains the returned color space.
        unsafe { Retained::retain_raw(raw) }.expect("+[NSColorSpace sRGBColorSpace] returned NULL")
    }

    /// Returns the extended sRGB color space (`+[NSColorSpace extendedSRGBColorSpace]`).
    #[inline]
    pub fn extended_srgb() -> Retained<Self> {
        let cls = class!(NSColorSpace);
        // SAFETY: Standard `NSColorSpace` singleton getter.
        let raw: *mut Self = unsafe { msg_send![cls, extendedSRGBColorSpace] };
        // SAFETY: Retains the returned color space.
        unsafe { Retained::retain_raw(raw) }
            .expect("+[NSColorSpace extendedSRGBColorSpace] returned NULL")
    }

    /// Returns the device RGB color space (`+[NSColorSpace deviceRGBColorSpace]`).
    #[inline]
    pub fn device_rgb() -> Retained<Self> {
        let cls = class!(NSColorSpace);
        // SAFETY: Standard `NSColorSpace` singleton getter.
        let raw: *mut Self = unsafe { msg_send![cls, deviceRGBColorSpace] };
        // SAFETY: Retains the returned color space.
        unsafe { Retained::retain_raw(raw) }
            .expect("+[NSColorSpace deviceRGBColorSpace] returned NULL")
    }

    /// Returns the Display P3 color space (`+[NSColorSpace displayP3ColorSpace]`).
    #[inline]
    pub fn display_p3() -> Retained<Self> {
        let cls = class!(NSColorSpace);
        // SAFETY: Standard `NSColorSpace` singleton getter.
        let raw: *mut Self = unsafe { msg_send![cls, displayP3ColorSpace] };
        // SAFETY: Retains the returned color space.
        unsafe { Retained::retain_raw(raw) }
            .expect("+[NSColorSpace displayP3ColorSpace] returned NULL")
    }

    /// Returns the underlying `CGColorSpace`, if any (`CGColorSpace`).
    #[cfg(feature = "core-graphics")]
    #[inline]
    pub fn cg_color_space(&self) -> Option<CfRef<CGColorSpace>> {
        // SAFETY: `self` is a valid `NSColorSpace`.
        let raw: CGColorSpaceRef = unsafe { msg_send![self.as_objc_ptr(), CGColorSpace] };
        // SAFETY: `raw` follows the Get Rule and is retained here if non-null.
        unsafe { CfRef::from_get_rule(raw) }
    }
}
