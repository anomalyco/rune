//! Ergonomic [`CfRef`] wrappers over `CoreGraphics` objects.

use core::ffi::c_void;
use core::ptr;

#[cfg(target_os = "macos")]
use crate::cf::{CFArray, CFDictionary};
use crate::cf::{CFData, CFString, CFStringRef, CfRef};
use crate::macros::opt_ptr;
use crate::runtime::{CGFloat, CGRect};

#[cfg(target_os = "macos")]
use super::sys::CGColorCreateGenericRGB;
#[cfg(target_os = "macos")]
use super::sys::{
    CGAssociateMouseAndMouseCursorPosition, CGDisplayCopyAllDisplayModes, CGDisplayCopyDisplayMode,
    CGDisplayFade, CGDisplayMode, CGDisplayModeCopyPixelEncoding, CGDisplayModeGetHeight,
    CGDisplayModeGetIOFlags, CGDisplayModeGetPixelHeight, CGDisplayModeGetPixelWidth,
    CGDisplayModeGetRefreshRate, CGDisplayModeGetWidth,
};
use super::sys::{
    CGBitmapContextCreate, CGBitmapContextCreateImage, CGColor, CGColorCreate, CGColorCreateSRGB,
    CGColorEqualToColor, CGColorGetColorSpace, CGColorGetComponents, CGColorGetNumberOfComponents,
    CGColorSpace, CGColorSpaceCreateDeviceGray, CGColorSpaceCreateDeviceRGB,
    CGColorSpaceCreateWithName, CGColorSpaceGetModel, CGColorSpaceGetName,
    CGColorSpaceGetNumberOfComponents, CGColorSpaceIsWideGamutRGB, CGContext, CGContextClearRect,
    CGContextDrawImage, CGContextFlush, CGContextRestoreGState, CGContextSaveGState,
    CGContextScaleCTM, CGContextSetAllowsFontSmoothing, CGContextSetGrayFillColor,
    CGContextSetRGBFillColor, CGContextSetShouldAntialias, CGContextSetShouldSmoothFonts,
    CGContextTranslateCTM, CGDataProvider, CGDataProviderCreateWithCFData, CGImage, CGImageCreate,
    CGImageGetAlphaInfo, CGImageGetBitmapInfo, CGImageGetBitsPerComponent, CGImageGetBitsPerPixel,
    CGImageGetBytesPerRow, CGImageGetColorSpace, CGImageGetHeight, CGImageGetWidth,
    kCGColorSpaceDisplayP3, kCGColorSpaceExtendedLinearSRGB, kCGColorSpaceExtendedSRGB,
    kCGColorSpaceSRGB,
};
#[cfg(target_os = "macos")]
use super::types::{
    BooleanT, CGDirectDisplayID, CGDisplayBlendFraction, CGDisplayFadeInterval,
    CGDisplayFadeReservationToken, CGError,
};
use super::types::{CGBitmapInfo, CGColorRenderingIntent, CGColorSpaceModel, CGImageAlphaInfo};

impl CGColorSpace {
    /// Creates a device-dependent grayscale color space.
    #[inline]
    pub fn new_device_gray() -> Option<CfRef<Self>> {
        // SAFETY: Always safe to call; returns a `+1` object per the Create Rule.
        let raw = unsafe { CGColorSpaceCreateDeviceGray() };
        // SAFETY: `raw` is `+1` retained per the Create Rule.
        unsafe { CfRef::from_create_rule(raw) }
    }

    /// Creates a device-dependent RGB color space.
    #[inline]
    pub fn new_device_rgb() -> Option<CfRef<Self>> {
        // SAFETY: Always safe to call; returns a `+1` object per the Create Rule.
        let raw = unsafe { CGColorSpaceCreateDeviceRGB() };
        // SAFETY: `raw` is `+1` retained per the Create Rule.
        unsafe { CfRef::from_create_rule(raw) }
    }

    /// Creates a color space by CoreGraphics name constant (`kCGColorSpace*`).
    ///
    /// # Safety
    ///
    /// If non-null, `name` must be a valid `CFStringRef`.
    #[inline]
    pub unsafe fn with_name(name: CFStringRef) -> Option<CfRef<Self>> {
        // SAFETY: Caller guarantees `name` is null or a valid `CFStringRef`.
        let raw = unsafe { CGColorSpaceCreateWithName(name) };
        // SAFETY: `raw` is `+1` retained per the Create Rule.
        unsafe { CfRef::from_create_rule(raw) }
    }

    /// Creates the standard sRGB color space (`kCGColorSpaceSRGB`).
    #[inline]
    pub fn srgb() -> Option<CfRef<Self>> {
        // SAFETY: `kCGColorSpaceSRGB` is an immutable `CoreGraphics` constant.
        unsafe { Self::with_name(kCGColorSpaceSRGB) }
    }

    /// Creates the Display P3 color space (`kCGColorSpaceDisplayP3`).
    #[inline]
    pub fn display_p3() -> Option<CfRef<Self>> {
        // SAFETY: `kCGColorSpaceDisplayP3` is an immutable `CoreGraphics` constant.
        unsafe { Self::with_name(kCGColorSpaceDisplayP3) }
    }

    /// Creates the extended sRGB color space (`kCGColorSpaceExtendedSRGB`).
    #[inline]
    pub fn extended_srgb() -> Option<CfRef<Self>> {
        // SAFETY: `kCGColorSpaceExtendedSRGB` is an immutable `CoreGraphics` constant.
        unsafe { Self::with_name(kCGColorSpaceExtendedSRGB) }
    }

    /// Creates the extended linear sRGB color space (`kCGColorSpaceExtendedLinearSRGB`).
    #[inline]
    pub fn extended_linear_srgb() -> Option<CfRef<Self>> {
        // SAFETY: `kCGColorSpaceExtendedLinearSRGB` is an immutable `CoreGraphics` constant.
        unsafe { Self::with_name(kCGColorSpaceExtendedLinearSRGB) }
    }

    /// Returns the name of this color space, if named (`CGColorSpaceGetName`).
    #[inline]
    pub fn name(&self) -> Option<CfRef<CFString>> {
        // SAFETY: `self` is a valid `CGColorSpace`; `CGColorSpaceGetName` follows the Get Rule.
        let raw = unsafe { CGColorSpaceGetName(ptr::from_ref(self)) };
        // SAFETY: Retains the borrowed `CFStringRef` if non-null.
        unsafe { CfRef::from_get_rule(raw) }
    }

    /// Returns the number of color components (excluding alpha).
    #[inline]
    pub fn number_of_components(&self) -> usize {
        // SAFETY: `self` is a valid `CGColorSpace`.
        unsafe { CGColorSpaceGetNumberOfComponents(ptr::from_ref(self)) }
    }

    /// Returns the color space model.
    #[inline]
    pub fn model(&self) -> CGColorSpaceModel {
        // SAFETY: `self` is a valid `CGColorSpace`.
        unsafe { CGColorSpaceGetModel(ptr::from_ref(self)) }
    }

    /// Returns `true` if this is a wide-gamut RGB color space.
    #[inline]
    pub fn is_wide_gamut_rgb(&self) -> bool {
        // SAFETY: `self` is a valid `CGColorSpace`.
        unsafe { CGColorSpaceIsWideGamutRGB(ptr::from_ref(self)) }
    }
}

impl CGColor {
    /// Creates a `CGColor` in `space` from `components` (including alpha).
    ///
    /// # Safety
    ///
    /// `components` must point to at least `space.number_of_components() + 1`
    /// initialized `CGFloat` values (or be null when `space` is `None`).
    #[inline]
    pub unsafe fn new(
        space: Option<&CGColorSpace>,
        components: *const CGFloat,
    ) -> Option<CfRef<Self>> {
        // SAFETY: `space` is null or valid; caller guarantees `components` length.
        let raw = unsafe { CGColorCreate(opt_ptr(space), components) };
        // SAFETY: `raw` is `+1` retained per the Create Rule.
        unsafe { CfRef::from_create_rule(raw) }
    }

    /// Creates a `CGColor` in the sRGB color space.
    #[inline]
    pub fn new_srgb(
        red: CGFloat,
        green: CGFloat,
        blue: CGFloat,
        alpha: CGFloat,
    ) -> Option<CfRef<Self>> {
        // SAFETY: Always safe to call; returns a `+1` object per the Create Rule.
        let raw = unsafe { CGColorCreateSRGB(red, green, blue, alpha) };
        // SAFETY: `raw` is `+1` retained per the Create Rule.
        unsafe { CfRef::from_create_rule(raw) }
    }

    /// Creates a `CGColor` in the generic RGB color space (macOS only).
    #[cfg(target_os = "macos")]
    #[inline]
    pub fn new_generic_rgb(
        red: CGFloat,
        green: CGFloat,
        blue: CGFloat,
        alpha: CGFloat,
    ) -> Option<CfRef<Self>> {
        // SAFETY: Always safe to call; returns a `+1` object per the Create Rule.
        let raw = unsafe { CGColorCreateGenericRGB(red, green, blue, alpha) };
        // SAFETY: `raw` is `+1` retained per the Create Rule.
        unsafe { CfRef::from_create_rule(raw) }
    }

    /// Returns the number of components (including alpha).
    #[inline]
    pub fn number_of_components(&self) -> usize {
        // SAFETY: `self` is a valid `CGColor`.
        unsafe { CGColorGetNumberOfComponents(ptr::from_ref(self)) }
    }

    /// Returns a pointer to the component array (valid while `self` is alive).
    #[inline]
    pub fn components(&self) -> *const CGFloat {
        // SAFETY: `self` is a valid `CGColor`.
        unsafe { CGColorGetComponents(ptr::from_ref(self)) }
    }

    /// Returns the retained color space of this color.
    #[inline]
    pub fn color_space(&self) -> Option<CfRef<CGColorSpace>> {
        // SAFETY: `self` is a valid `CGColor`; `CGColorGetColorSpace` follows the Get Rule.
        let raw = unsafe { CGColorGetColorSpace(ptr::from_ref(self)) };
        // SAFETY: Retains the borrowed `CGColorSpaceRef` if non-null.
        unsafe { CfRef::from_get_rule(raw) }
    }

    /// Returns `true` if `self` and `other` represent equal colors.
    #[inline]
    pub fn equal_to_color(&self, other: &Self) -> bool {
        // SAFETY: Both `self` and `other` are valid `CGColor` instances.
        unsafe { CGColorEqualToColor(ptr::from_ref(self), ptr::from_ref(other)) }
    }
}

impl CGDataProvider {
    /// Creates a data provider backed by `data`.
    #[inline]
    pub fn with_cf_data(data: &CFData) -> Option<CfRef<Self>> {
        // SAFETY: `data` is a valid `CFData`; CoreGraphics retains it.
        let raw = unsafe { CGDataProviderCreateWithCFData(ptr::from_ref(data)) };
        // SAFETY: `raw` is `+1` retained per the Create Rule.
        unsafe { CfRef::from_create_rule(raw) }
    }
}

impl CGImage {
    /// Creates a `CGImage` from `provider` (`CGImageCreate`).
    ///
    /// # Safety
    ///
    /// `provider` must supply at least `bytes_per_row * height` readable bytes
    /// matching the pixel layout, and if `decode` is non-null it must point to
    /// `2 * number_of_components` valid `CGFloat` values.
    #[inline]
    pub unsafe fn new(
        width: usize,
        height: usize,
        bits_per_component: usize,
        bits_per_pixel: usize,
        bytes_per_row: usize,
        space: Option<&CGColorSpace>,
        bitmap_info: CGBitmapInfo,
        provider: Option<&CGDataProvider>,
        decode: *const CGFloat,
        should_interpolate: bool,
        intent: CGColorRenderingIntent,
    ) -> Option<CfRef<Self>> {
        // SAFETY: Caller guarantees pixel buffer bounds and optional `decode` array.
        let raw = unsafe {
            CGImageCreate(
                width,
                height,
                bits_per_component,
                bits_per_pixel,
                bytes_per_row,
                opt_ptr(space),
                bitmap_info,
                opt_ptr(provider),
                decode,
                should_interpolate,
                intent,
            )
        };
        // SAFETY: `raw` is `+1` retained per the Create Rule.
        unsafe { CfRef::from_create_rule(raw) }
    }

    /// Returns the image width in pixels.
    #[inline]
    pub fn width(&self) -> usize {
        // SAFETY: `self` is a valid `CGImage`.
        unsafe { CGImageGetWidth(ptr::from_ref(self)) }
    }

    /// Returns the image height in pixels.
    #[inline]
    pub fn height(&self) -> usize {
        // SAFETY: `self` is a valid `CGImage`.
        unsafe { CGImageGetHeight(ptr::from_ref(self)) }
    }

    /// Returns the bits per color component.
    #[inline]
    pub fn bits_per_component(&self) -> usize {
        // SAFETY: `self` is a valid `CGImage`.
        unsafe { CGImageGetBitsPerComponent(ptr::from_ref(self)) }
    }

    /// Returns the bits per pixel.
    #[inline]
    pub fn bits_per_pixel(&self) -> usize {
        // SAFETY: `self` is a valid `CGImage`.
        unsafe { CGImageGetBitsPerPixel(ptr::from_ref(self)) }
    }

    /// Returns the stride in bytes per row.
    #[inline]
    pub fn bytes_per_row(&self) -> usize {
        // SAFETY: `self` is a valid `CGImage`.
        unsafe { CGImageGetBytesPerRow(ptr::from_ref(self)) }
    }

    /// Returns the retained color space of this image.
    #[inline]
    pub fn color_space(&self) -> Option<CfRef<CGColorSpace>> {
        // SAFETY: `self` is a valid `CGImage`; `CGImageGetColorSpace` follows the Get Rule.
        let raw = unsafe { CGImageGetColorSpace(ptr::from_ref(self)) };
        // SAFETY: Retains the borrowed `CGColorSpaceRef` if non-null.
        unsafe { CfRef::from_get_rule(raw) }
    }

    /// Returns the alpha channel layout.
    #[inline]
    pub fn alpha_info(&self) -> CGImageAlphaInfo {
        // SAFETY: `self` is a valid `CGImage`.
        unsafe { CGImageGetAlphaInfo(ptr::from_ref(self)) }
    }

    /// Returns the full bitmap info flags.
    #[inline]
    pub fn bitmap_info(&self) -> CGBitmapInfo {
        // SAFETY: `self` is a valid `CGImage`.
        unsafe { CGImageGetBitmapInfo(ptr::from_ref(self)) }
    }
}

impl CGContext {
    /// Creates a bitmap graphics context (`CGBitmapContextCreate`).
    ///
    /// # Safety
    ///
    /// If non-null, `data` must be writable for `bytes_per_row * height` bytes
    /// and remain valid until the returned context (and any `CGImage` created
    /// from it) is released.
    #[inline]
    pub unsafe fn new_bitmap(
        data: *mut c_void,
        width: usize,
        height: usize,
        bits_per_component: usize,
        bytes_per_row: usize,
        space: Option<&CGColorSpace>,
        bitmap_info: u32,
    ) -> Option<CfRef<Self>> {
        // SAFETY: Caller guarantees `data` validity and lifetime.
        let raw = unsafe {
            CGBitmapContextCreate(
                data,
                width,
                height,
                bits_per_component,
                bytes_per_row,
                opt_ptr(space),
                bitmap_info,
            )
        };
        // SAFETY: `raw` is `+1` retained per the Create Rule.
        unsafe { CfRef::from_create_rule(raw) }
    }

    /// Snapshots a bitmap context into a `CGImage` (`CGBitmapContextCreateImage`).
    #[inline]
    pub fn create_image(&self) -> Option<CfRef<CGImage>> {
        // SAFETY: `self` is a valid `CGContext`.
        let raw = unsafe { CGBitmapContextCreateImage(ptr::from_ref(self)) };
        // SAFETY: `raw` is `+1` retained per the Create Rule.
        unsafe { CfRef::from_create_rule(raw) }
    }

    /// Enables or disables antialiasing.
    #[inline]
    pub fn set_should_antialias(&self, should_antialias: bool) {
        // SAFETY: `self` is a valid `CGContext`.
        unsafe { CGContextSetShouldAntialias(ptr::from_ref(self), should_antialias) };
    }

    /// Enables or disables font smoothing permission.
    #[inline]
    pub fn set_allows_font_smoothing(&self, allows_font_smoothing: bool) {
        // SAFETY: `self` is a valid `CGContext`.
        unsafe { CGContextSetAllowsFontSmoothing(ptr::from_ref(self), allows_font_smoothing) };
    }

    /// Enables or disables font smoothing.
    #[inline]
    pub fn set_should_smooth_fonts(&self, should_smooth_fonts: bool) {
        // SAFETY: `self` is a valid `CGContext`.
        unsafe { CGContextSetShouldSmoothFonts(ptr::from_ref(self), should_smooth_fonts) };
    }

    /// Sets the fill color to a grayscale value and alpha.
    #[inline]
    pub fn set_gray_fill_color(&self, gray: CGFloat, alpha: CGFloat) {
        // SAFETY: `self` is a valid `CGContext`.
        unsafe { CGContextSetGrayFillColor(ptr::from_ref(self), gray, alpha) };
    }

    /// Sets the fill color to an RGBA value.
    #[inline]
    pub fn set_rgb_fill_color(&self, red: CGFloat, green: CGFloat, blue: CGFloat, alpha: CGFloat) {
        // SAFETY: `self` is a valid `CGContext`.
        unsafe { CGContextSetRGBFillColor(ptr::from_ref(self), red, green, blue, alpha) };
    }

    /// Draws `image` into `rect`.
    #[inline]
    pub fn draw_image(&self, rect: CGRect, image: Option<&CGImage>) {
        // SAFETY: `self` is valid; `image` is null or valid.
        unsafe { CGContextDrawImage(ptr::from_ref(self), rect, opt_ptr(image)) };
    }

    /// Clears `rect` to transparent.
    #[inline]
    pub fn clear_rect(&self, rect: CGRect) {
        // SAFETY: `self` is a valid `CGContext`.
        unsafe { CGContextClearRect(ptr::from_ref(self), rect) };
    }

    /// Pushes a copy of the current graphics state.
    #[inline]
    pub fn save_gstate(&self) {
        // SAFETY: `self` is a valid `CGContext`.
        unsafe { CGContextSaveGState(ptr::from_ref(self)) };
    }

    /// Pops the current graphics state.
    #[inline]
    pub fn restore_gstate(&self) {
        // SAFETY: `self` is a valid `CGContext`.
        unsafe { CGContextRestoreGState(ptr::from_ref(self)) };
    }

    /// Translates the user-space coordinate origin.
    #[inline]
    pub fn translate_ctm(&self, tx: CGFloat, ty: CGFloat) {
        // SAFETY: `self` is a valid `CGContext`.
        unsafe { CGContextTranslateCTM(ptr::from_ref(self), tx, ty) };
    }

    /// Scales the user-space coordinate system.
    #[inline]
    pub fn scale_ctm(&self, sx: CGFloat, sy: CGFloat) {
        // SAFETY: `self` is a valid `CGContext`.
        unsafe { CGContextScaleCTM(ptr::from_ref(self), sx, sy) };
    }

    /// Flushes all pending drawing to the destination.
    #[inline]
    pub fn flush(&self) {
        // SAFETY: `self` is a valid `CGContext`.
        unsafe { CGContextFlush(ptr::from_ref(self)) };
    }
}

#[cfg(target_os = "macos")]
impl CGDisplayMode {
    /// Returns the mode width in points.
    #[inline]
    pub fn width(&self) -> usize {
        // SAFETY: `self` is a valid `CGDisplayMode`.
        unsafe { CGDisplayModeGetWidth(ptr::from_ref(self)) }
    }

    /// Returns the mode height in points.
    #[inline]
    pub fn height(&self) -> usize {
        // SAFETY: `self` is a valid `CGDisplayMode`.
        unsafe { CGDisplayModeGetHeight(ptr::from_ref(self)) }
    }

    /// Returns the mode width in backing pixels.
    #[inline]
    pub fn pixel_width(&self) -> usize {
        // SAFETY: `self` is a valid `CGDisplayMode`.
        unsafe { CGDisplayModeGetPixelWidth(ptr::from_ref(self)) }
    }

    /// Returns the mode height in backing pixels.
    #[inline]
    pub fn pixel_height(&self) -> usize {
        // SAFETY: `self` is a valid `CGDisplayMode`.
        unsafe { CGDisplayModeGetPixelHeight(ptr::from_ref(self)) }
    }

    /// Returns the refresh rate in Hz (or `0.0` when unspecified).
    #[inline]
    pub fn refresh_rate(&self) -> f64 {
        // SAFETY: `self` is a valid `CGDisplayMode`.
        unsafe { CGDisplayModeGetRefreshRate(ptr::from_ref(self)) }
    }

    /// Copies the deprecated pixel encoding string (`IOKit` bit-depth mask).
    #[inline]
    pub fn pixel_encoding(&self) -> Option<CfRef<CFString>> {
        // SAFETY: `self` is a valid `CGDisplayMode`; follows the Copy Rule.
        let raw = unsafe { CGDisplayModeCopyPixelEncoding(ptr::from_ref(self)) };
        // SAFETY: `raw` is `+1` retained per the Copy Rule.
        unsafe { CfRef::from_create_rule(raw) }
    }

    /// Returns the `IOKit` display mode flags.
    #[inline]
    pub fn io_flags(&self) -> u32 {
        // SAFETY: `self` is a valid `CGDisplayMode`.
        unsafe { CGDisplayModeGetIOFlags(ptr::from_ref(self)) }
    }
}

/// Copies the current display mode for `display` (macOS only).
#[cfg(target_os = "macos")]
#[inline]
pub fn copy_display_mode(display: CGDirectDisplayID) -> Option<CfRef<CGDisplayMode>> {
    // SAFETY: `CGDisplayCopyDisplayMode` returns a `+1` mode or null.
    let raw = unsafe { CGDisplayCopyDisplayMode(display) };
    // SAFETY: `raw` is `+1` retained per the Copy Rule.
    unsafe { CfRef::from_create_rule(raw) }
}

/// Copies all display modes for `display` as a `CFArray` of `CGDisplayModeRef` (macOS only).
///
/// # Safety
///
/// If provided, `options` must contain valid `CGDisplayCopyAllDisplayModes` keys/values.
#[cfg(target_os = "macos")]
#[inline]
pub unsafe fn copy_all_display_modes(
    display: CGDirectDisplayID,
    options: Option<&CFDictionary>,
) -> Option<CfRef<CFArray>> {
    // SAFETY: Caller guarantees `options` validity; follows the Copy Rule.
    let raw = unsafe { CGDisplayCopyAllDisplayModes(display, opt_ptr(options)) };
    // SAFETY: `raw` is `+1` retained per the Copy Rule.
    unsafe { CfRef::from_create_rule(raw) }
}

/// Connects or disconnects mouse movement from cursor position (macOS only).
#[cfg(target_os = "macos")]
#[inline]
pub fn associate_mouse_and_cursor(connected: bool) -> CGError {
    // SAFETY: `CGAssociateMouseAndMouseCursorPosition` takes a `boolean_t` scalar.
    unsafe { CGAssociateMouseAndMouseCursorPosition(BooleanT::from(connected)) }
}

/// Performs a single display fade step using a reserved `token` (macOS only).
#[cfg(target_os = "macos")]
#[inline]
pub fn display_fade(
    token: CGDisplayFadeReservationToken,
    duration: CGDisplayFadeInterval,
    start_blend: CGDisplayBlendFraction,
    end_blend: CGDisplayBlendFraction,
    red_blend: f32,
    green_blend: f32,
    blue_blend: f32,
    synchronous: bool,
) -> CGError {
    // SAFETY: All parameters are scalars; `CoreGraphics` validates `token`.
    unsafe {
        CGDisplayFade(
            token,
            duration,
            start_blend,
            end_blend,
            red_blend,
            green_blend,
            blue_blend,
            BooleanT::from(synchronous),
        )
    }
}
