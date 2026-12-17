//! Raw `CoreGraphics` opaque types, reference aliases, and foreign bindings.

use core::ffi::c_void;
#[cfg(target_os = "macos")]
use core::ffi::{c_double, c_float};

#[cfg(target_os = "macos")]
use crate::cf::{CFArrayRef, CFDictionaryRef};
use crate::cf::{CFDataRef, CFStringRef, CFTypeID};
#[cfg(target_os = "macos")]
use crate::runtime::CGPoint;
use crate::runtime::{CGFloat, CGRect};

#[cfg(target_os = "macos")]
use super::types::{
    BooleanT, CGDirectDisplayID, CGDisplayBlendFraction, CGDisplayFadeInterval,
    CGDisplayFadeReservationToken, CGDisplayReservationInterval, CGError, CGWindowLevel,
    CGWindowLevelKey,
};
use super::types::{CGBitmapInfo, CGColorRenderingIntent, CGColorSpaceModel, CGImageAlphaInfo};

define_cf_type! {
    /// Opaque `CGColorSpace` CoreFoundation-bridged object.
    pub struct CGColorSpace;
}
define_cf_type! {
    /// Opaque `CGColor` CoreFoundation-bridged object.
    pub struct CGColor;
}
define_cf_type! {
    /// Opaque `CGDataProvider` CoreFoundation-bridged object.
    pub struct CGDataProvider;
}
define_cf_type! {
    /// Opaque `CGImage` CoreFoundation-bridged object.
    pub struct CGImage;
}
define_cf_type! {
    /// Opaque `CGContext` CoreFoundation-bridged object.
    pub struct CGContext;
}
define_cf_type! {
    /// Opaque `CGFont` CoreFoundation-bridged object.
    pub struct CGFont;
}
define_cf_type! {
    /// Opaque `CGPath` CoreFoundation-bridged object.
    pub struct CGPath;
}
#[cfg(target_os = "macos")]
define_cf_type! {
    /// Opaque `CGDisplayMode` CoreFoundation-bridged object (macOS only).
    pub struct CGDisplayMode;
}

/// Raw `CGColorSpaceRef`.
pub type CGColorSpaceRef = *const CGColorSpace;
/// Raw `CGColorRef`.
pub type CGColorRef = *const CGColor;
/// Raw `CGDataProviderRef`.
pub type CGDataProviderRef = *const CGDataProvider;
/// Raw `CGImageRef`.
pub type CGImageRef = *const CGImage;
/// Raw `CGContextRef`.
pub type CGContextRef = *const CGContext;
/// Raw `CGFontRef`.
pub type CGFontRef = *const CGFont;
/// Raw `CGPathRef`.
pub type CGPathRef = *const CGPath;
/// Raw `CGDisplayModeRef` (macOS only).
#[cfg(target_os = "macos")]
pub type CGDisplayModeRef = *const CGDisplayMode;

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    pub static kCGColorSpaceGenericGray: CFStringRef;
    pub static kCGColorSpaceGenericRGBLinear: CFStringRef;
    pub static kCGColorSpaceSRGB: CFStringRef;
    pub static kCGColorSpaceLinearSRGB: CFStringRef;
    pub static kCGColorSpaceExtendedSRGB: CFStringRef;
    pub static kCGColorSpaceExtendedLinearSRGB: CFStringRef;
    pub static kCGColorSpaceDisplayP3: CFStringRef;
    pub static kCGColorSpaceExtendedDisplayP3: CFStringRef;
    pub static kCGColorSpaceITUR_709: CFStringRef;
    pub static kCGColorSpaceITUR_2020: CFStringRef;
    pub static kCGColorSpaceITUR_2100_PQ: CFStringRef;
    pub static kCGColorSpaceITUR_2100_HLG: CFStringRef;
}

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C-unwind" {
    pub fn CGColorSpaceGetTypeID() -> CFTypeID;
    pub fn CGColorSpaceCreateDeviceGray() -> CGColorSpaceRef;
    pub fn CGColorSpaceCreateDeviceRGB() -> CGColorSpaceRef;
    pub fn CGColorSpaceCreateWithName(name: CFStringRef) -> CGColorSpaceRef;
    pub fn CGColorSpaceGetName(space: CGColorSpaceRef) -> CFStringRef;
    pub fn CGColorSpaceCopyName(space: CGColorSpaceRef) -> CFStringRef;
    pub fn CGColorSpaceGetNumberOfComponents(space: CGColorSpaceRef) -> usize;
    pub fn CGColorSpaceGetModel(space: CGColorSpaceRef) -> CGColorSpaceModel;
    pub fn CGColorSpaceIsWideGamutRGB(space: CGColorSpaceRef) -> bool;

    pub fn CGColorGetTypeID() -> CFTypeID;
    pub fn CGColorCreate(space: CGColorSpaceRef, components: *const CGFloat) -> CGColorRef;
    #[cfg(target_os = "macos")]
    pub fn CGColorCreateGenericRGB(
        red: CGFloat,
        green: CGFloat,
        blue: CGFloat,
        alpha: CGFloat,
    ) -> CGColorRef;
    pub fn CGColorCreateSRGB(
        red: CGFloat,
        green: CGFloat,
        blue: CGFloat,
        alpha: CGFloat,
    ) -> CGColorRef;
    pub fn CGColorEqualToColor(color1: CGColorRef, color2: CGColorRef) -> bool;
    pub fn CGColorGetNumberOfComponents(color: CGColorRef) -> usize;
    pub fn CGColorGetComponents(color: CGColorRef) -> *const CGFloat;
    pub fn CGColorGetColorSpace(color: CGColorRef) -> CGColorSpaceRef;

    pub fn CGDataProviderGetTypeID() -> CFTypeID;
    pub fn CGDataProviderCreateWithCFData(data: CFDataRef) -> CGDataProviderRef;

    pub fn CGImageGetTypeID() -> CFTypeID;
    pub fn CGImageCreate(
        width: usize,
        height: usize,
        bits_per_component: usize,
        bits_per_pixel: usize,
        bytes_per_row: usize,
        space: CGColorSpaceRef,
        bitmap_info: CGBitmapInfo,
        provider: CGDataProviderRef,
        decode: *const CGFloat,
        should_interpolate: bool,
        intent: CGColorRenderingIntent,
    ) -> CGImageRef;
    pub fn CGImageGetWidth(image: CGImageRef) -> usize;
    pub fn CGImageGetHeight(image: CGImageRef) -> usize;
    pub fn CGImageGetBitsPerComponent(image: CGImageRef) -> usize;
    pub fn CGImageGetBitsPerPixel(image: CGImageRef) -> usize;
    pub fn CGImageGetBytesPerRow(image: CGImageRef) -> usize;
    pub fn CGImageGetColorSpace(image: CGImageRef) -> CGColorSpaceRef;
    pub fn CGImageGetAlphaInfo(image: CGImageRef) -> CGImageAlphaInfo;
    pub fn CGImageGetBitmapInfo(image: CGImageRef) -> CGBitmapInfo;

    pub fn CGFontGetTypeID() -> CFTypeID;
    pub fn CGPathGetTypeID() -> CFTypeID;

    pub fn CGContextGetTypeID() -> CFTypeID;
    pub fn CGBitmapContextCreate(
        data: *mut c_void,
        width: usize,
        height: usize,
        bits_per_component: usize,
        bytes_per_row: usize,
        space: CGColorSpaceRef,
        bitmap_info: u32,
    ) -> CGContextRef;
    pub fn CGBitmapContextCreateImage(context: CGContextRef) -> CGImageRef;
    pub fn CGContextSaveGState(c: CGContextRef);
    pub fn CGContextRestoreGState(c: CGContextRef);
    pub fn CGContextScaleCTM(c: CGContextRef, sx: CGFloat, sy: CGFloat);
    pub fn CGContextTranslateCTM(c: CGContextRef, tx: CGFloat, ty: CGFloat);
    pub fn CGContextClearRect(c: CGContextRef, rect: CGRect);
    pub fn CGContextSetGrayFillColor(c: CGContextRef, gray: CGFloat, alpha: CGFloat);
    pub fn CGContextSetRGBFillColor(
        c: CGContextRef,
        red: CGFloat,
        green: CGFloat,
        blue: CGFloat,
        alpha: CGFloat,
    );
    pub fn CGContextDrawImage(c: CGContextRef, rect: CGRect, image: CGImageRef);
    pub fn CGContextFlush(c: CGContextRef);
    pub fn CGContextSetShouldAntialias(c: CGContextRef, should_antialias: bool);
    pub fn CGContextSetShouldSmoothFonts(c: CGContextRef, should_smooth_fonts: bool);
    pub fn CGContextSetAllowsFontSmoothing(c: CGContextRef, allows_font_smoothing: bool);

    #[cfg(target_os = "macos")]
    pub fn CGMainDisplayID() -> CGDirectDisplayID;
    #[cfg(target_os = "macos")]
    pub fn CGGetActiveDisplayList(
        max_displays: u32,
        active_displays: *mut CGDirectDisplayID,
        display_count: *mut u32,
    ) -> CGError;
    #[cfg(target_os = "macos")]
    pub fn CGDisplayBounds(display: CGDirectDisplayID) -> CGRect;
    #[cfg(target_os = "macos")]
    pub fn CGDisplayPixelsWide(display: CGDirectDisplayID) -> usize;
    #[cfg(target_os = "macos")]
    pub fn CGDisplayPixelsHigh(display: CGDirectDisplayID) -> usize;
    #[cfg(target_os = "macos")]
    pub fn CGDisplayVendorNumber(display: CGDirectDisplayID) -> u32;
    #[cfg(target_os = "macos")]
    pub fn CGDisplayModelNumber(display: CGDirectDisplayID) -> u32;
    #[cfg(target_os = "macos")]
    pub fn CGDisplaySerialNumber(display: CGDirectDisplayID) -> u32;
    #[cfg(target_os = "macos")]
    pub fn CGDisplayCopyDisplayMode(display: CGDirectDisplayID) -> CGDisplayModeRef;
    #[cfg(target_os = "macos")]
    pub fn CGDisplayCopyAllDisplayModes(
        display: CGDirectDisplayID,
        options: CFDictionaryRef,
    ) -> CFArrayRef;
    #[cfg(target_os = "macos")]
    pub fn CGDisplaySetDisplayMode(
        display: CGDirectDisplayID,
        mode: CGDisplayModeRef,
        options: CFDictionaryRef,
    ) -> CGError;
    #[cfg(target_os = "macos")]
    pub fn CGDisplayCapture(display: CGDirectDisplayID) -> CGError;
    #[cfg(target_os = "macos")]
    pub fn CGDisplayRelease(display: CGDirectDisplayID) -> CGError;
    #[cfg(target_os = "macos")]
    pub fn CGRestorePermanentDisplayConfiguration();
    #[cfg(target_os = "macos")]
    pub fn CGDisplayModeGetTypeID() -> CFTypeID;
    #[cfg(target_os = "macos")]
    pub fn CGDisplayModeGetWidth(mode: CGDisplayModeRef) -> usize;
    #[cfg(target_os = "macos")]
    pub fn CGDisplayModeGetHeight(mode: CGDisplayModeRef) -> usize;
    #[cfg(target_os = "macos")]
    pub fn CGDisplayModeGetPixelWidth(mode: CGDisplayModeRef) -> usize;
    #[cfg(target_os = "macos")]
    pub fn CGDisplayModeGetPixelHeight(mode: CGDisplayModeRef) -> usize;
    #[cfg(target_os = "macos")]
    pub fn CGDisplayModeGetRefreshRate(mode: CGDisplayModeRef) -> c_double;
    #[cfg(target_os = "macos")]
    pub fn CGDisplayModeCopyPixelEncoding(mode: CGDisplayModeRef) -> CFStringRef;
    #[cfg(target_os = "macos")]
    pub fn CGDisplayModeGetIOFlags(mode: CGDisplayModeRef) -> u32;
    #[cfg(target_os = "macos")]
    pub fn CGAcquireDisplayFadeReservation(
        seconds: CGDisplayReservationInterval,
        token: *mut CGDisplayFadeReservationToken,
    ) -> CGError;
    #[cfg(target_os = "macos")]
    pub fn CGReleaseDisplayFadeReservation(token: CGDisplayFadeReservationToken) -> CGError;
    #[cfg(target_os = "macos")]
    pub fn CGDisplayFade(
        token: CGDisplayFadeReservationToken,
        duration: CGDisplayFadeInterval,
        start_blend: CGDisplayBlendFraction,
        end_blend: CGDisplayBlendFraction,
        red_blend: c_float,
        green_blend: c_float,
        blue_blend: c_float,
        synchronous: BooleanT,
    ) -> CGError;
    #[cfg(target_os = "macos")]
    pub fn CGWarpMouseCursorPosition(new_cursor_position: CGPoint) -> CGError;
    #[cfg(target_os = "macos")]
    pub fn CGAssociateMouseAndMouseCursorPosition(connected: BooleanT) -> CGError;
    #[cfg(target_os = "macos")]
    pub fn CGWindowLevelForKey(key: CGWindowLevelKey) -> CGWindowLevel;
    #[cfg(target_os = "macos")]
    pub fn CGShieldingWindowLevel() -> CGWindowLevel;
}
