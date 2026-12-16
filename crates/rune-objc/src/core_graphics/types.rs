//! Value types, integer enums, bitflags, and constants for `CoreGraphics`.

#![allow(non_upper_case_globals)]

#[cfg(not(target_arch = "x86_64"))]
use core::ffi::c_int;
#[cfg(target_arch = "x86_64")]
use core::ffi::c_uint;

/// Mach `boolean_t` used by legacy CoreGraphics display and cursor APIs.
///
/// Matches Apple's `<mach/machine/boolean.h>`: `c_int` on `aarch64` (and 32-bit
/// targets), `c_uint` on `x86_64`.
#[cfg(not(target_arch = "x86_64"))]
pub type BooleanT = c_int;

/// Mach `boolean_t` used by legacy CoreGraphics display and cursor APIs.
///
/// Matches Apple's `<mach/machine/boolean.h>`: `c_int` on `aarch64` (and 32-bit
/// targets), `c_uint` on `x86_64`.
#[cfg(target_arch = "x86_64")]
pub type BooleanT = c_uint;

/// Index into a CoreGraphics font's glyph table (`CGFontIndex`).
pub type CGFontIndex = u16;
/// Glyph identifier (`CGGlyph`).
pub type CGGlyph = CGFontIndex;

/// Display identifier (`CGDirectDisplayID`).
pub type CGDirectDisplayID = u32;
/// Display fade reservation token (`CGDisplayFadeReservationToken`).
pub type CGDisplayFadeReservationToken = u32;
/// Display fade blend fraction in `0.0..=1.0` (`CGDisplayBlendFraction`).
pub type CGDisplayBlendFraction = f32;
/// Display fade duration in seconds (`CGDisplayFadeInterval`).
pub type CGDisplayFadeInterval = f32;
/// Display fade reservation duration in seconds (`CGDisplayReservationInterval`).
pub type CGDisplayReservationInterval = f32;
/// CoreGraphics window level (`CGWindowLevel`).
pub type CGWindowLevel = i32;

/// Sentinel returned/used when no display fade reservation is held.
pub const kCGDisplayFadeReservationInvalidToken: CGDisplayFadeReservationToken = 0;
/// Normal (unblended) display output fraction.
pub const kCGDisplayBlendNormal: CGDisplayBlendFraction = 0.0;
/// Solid fade-color display output fraction.
pub const kCGDisplayBlendSolidColor: CGDisplayBlendFraction = 1.0;
/// Maximum allowed display fade reservation interval in seconds.
pub const kCGMaxDisplayReservationInterval: CGDisplayReservationInterval = 15.0;

/// Number of reserved window levels at the top of the range.
pub const kCGNumReservedWindowLevels: i32 = 16;
/// Number of reserved base window levels at the bottom of the range.
pub const kCGNumReservedBaseWindowLevels: i32 = 5;
/// Base window level (`i32::MIN`).
pub const kCGBaseWindowLevel: CGWindowLevel = i32::MIN;
/// Minimum assignable window level.
pub const kCGMinimumWindowLevel: CGWindowLevel =
    kCGBaseWindowLevel + kCGNumReservedBaseWindowLevels;
/// Maximum assignable window level.
pub const kCGMaximumWindowLevel: CGWindowLevel = i32::MAX - kCGNumReservedWindowLevels;
/// Desktop background window level.
pub const kCGDesktopWindowLevel: CGWindowLevel = kCGMinimumWindowLevel + 20;
/// Desktop icon window level.
pub const kCGDesktopIconWindowLevel: CGWindowLevel = kCGDesktopWindowLevel + 20;
/// Backstop menu window level.
pub const kCGBackstopMenuLevel: CGWindowLevel = -20;
/// Standard application window level.
pub const kCGNormalWindowLevel: CGWindowLevel = 0;
/// Floating palette window level.
pub const kCGFloatingWindowLevel: CGWindowLevel = 3;
/// Torn-off menu window level.
pub const kCGTornOffMenuWindowLevel: CGWindowLevel = 3;
/// Modal panel window level.
pub const kCGModalPanelWindowLevel: CGWindowLevel = 8;
/// Utility window level.
pub const kCGUtilityWindowLevel: CGWindowLevel = 19;
/// Dock window level.
pub const kCGDockWindowLevel: CGWindowLevel = 20;
/// Main menu bar window level.
pub const kCGMainMenuWindowLevel: CGWindowLevel = 24;
/// Status item window level.
pub const kCGStatusWindowLevel: CGWindowLevel = 25;
/// Pop-up menu window level.
pub const kCGPopUpMenuWindowLevel: CGWindowLevel = 101;
/// Overlay window level.
pub const kCGOverlayWindowLevel: CGWindowLevel = 102;
/// Help tag window level.
pub const kCGHelpWindowLevel: CGWindowLevel = 200;
/// Dragging feedback window level.
pub const kCGDraggingWindowLevel: CGWindowLevel = 500;
/// Screen saver window level.
pub const kCGScreenSaverWindowLevel: CGWindowLevel = 1000;
/// Assistive technology high window level.
pub const kCGAssistiveTechHighWindowLevel: CGWindowLevel = 1500;
/// Cursor window level.
pub const kCGCursorWindowLevel: CGWindowLevel = kCGMaximumWindowLevel - 1;

define_enum! {
    /// Status code returned by CoreGraphics functions (`CGError`).
    pub struct CGError(i32) {
        const Success = 0;
        const Failure = 1000;
        const IllegalArgument = 1001;
        const InvalidConnection = 1002;
        const InvalidContext = 1003;
        const CannotComplete = 1004;
        const NotImplemented = 1006;
        const RangeCheck = 1007;
        const TypeCheck = 1008;
        const InvalidOperation = 1010;
        const NoneAvailable = 1011;
    }
}

define_enum! {
    /// Window level key accepted by `CGWindowLevelForKey`.
    pub struct CGWindowLevelKey(i32) {
        const BaseWindowLevelKey = 0;
        const MinimumWindowLevelKey = 1;
        const DesktopWindowLevelKey = 2;
        const BackstopMenuLevelKey = 3;
        const NormalWindowLevelKey = 4;
        const FloatingWindowLevelKey = 5;
        const TornOffMenuWindowLevelKey = 6;
        const DockWindowLevelKey = 7;
        const MainMenuWindowLevelKey = 8;
        const StatusWindowLevelKey = 9;
        const ModalPanelWindowLevelKey = 10;
        const PopUpMenuWindowLevelKey = 11;
        const DraggingWindowLevelKey = 12;
        const ScreenSaverWindowLevelKey = 13;
        const MaximumWindowLevelKey = 14;
        const OverlayWindowLevelKey = 15;
        const HelpWindowLevelKey = 16;
        const UtilityWindowLevelKey = 17;
        const DesktopIconWindowLevelKey = 18;
        const CursorWindowLevelKey = 19;
        const AssistiveTechHighWindowLevelKey = 20;
        const NumberOfWindowLevelKeys = 21;
    }
}

define_enum! {
    /// Alpha channel layout in a CoreGraphics bitmap or image (`CGImageAlphaInfo`).
    pub struct CGImageAlphaInfo(u32) {
        const None = 0;
        const PremultipliedLast = 1;
        const PremultipliedFirst = 2;
        const Last = 3;
        const First = 4;
        const NoneSkipLast = 5;
        const NoneSkipFirst = 6;
        const Only = 7;
    }
}

define_enum! {
    /// Component numeric representation in a CoreGraphics image (`CGImageComponentInfo`).
    pub struct CGImageComponentInfo(u32) {
        const Integer = 0;
        const Float = 1 << 8;
    }
}

define_enum! {
    /// Byte order of pixel components in a CoreGraphics image (`CGImageByteOrderInfo`).
    pub struct CGImageByteOrderInfo(u32) {
        const OrderMask = 0x7000;
        const OrderDefault = 0;
        const Order16Little = 0x1000;
        const Order32Little = 0x2000;
        const Order16Big = 0x3000;
        const Order32Big = 0x4000;
        const Order16Host = if cfg!(target_endian = "big") { 0x3000 } else { 0x1000 };
        const Order32Host = if cfg!(target_endian = "big") { 0x4000 } else { 0x2000 };
    }
}

define_enum! {
    /// Pixel packing mode in a CoreGraphics image (`CGImagePixelFormatInfo`).
    pub struct CGImagePixelFormatInfo(u32) {
        const Packed = 0;
        const RGB555 = 0x1_0000;
        const RGB565 = 0x2_0000;
        const RGB101010 = 0x3_0000;
        const RGBCIF10 = 0x4_0000;
    }
}

define_bitflags! {
    /// Component layout flags for bitmap contexts and `CGImage` (`CGBitmapInfo`).
    pub struct CGBitmapInfo(u32) {
        const AlphaInfoMask = 0x1F;
        const ComponentInfoMask = 0x0F00;
        const FloatInfoMask = 0x0F00;
        const ByteOrderInfoMask = 0x7000;
        const ByteOrderMask = 0x7000;
        const PixelFormatInfoMask = 0xF_0000;
        const FloatComponents = 1 << 8;
        const ByteOrderDefault = 0;
        const ByteOrder16Little = 0x1000;
        const ByteOrder32Little = 0x2000;
        const ByteOrder16Big = 0x3000;
        const ByteOrder32Big = 0x4000;
        const ByteOrder16Host = if cfg!(target_endian = "big") { 0x3000 } else { 0x1000 };
        const ByteOrder32Host = if cfg!(target_endian = "big") { 0x4000 } else { 0x2000 };
    }
}

define_enum! {
    /// Rendering intent for `CGImageCreate` (`CGColorRenderingIntent`).
    pub struct CGColorRenderingIntent(i32) {
        const RenderingIntentDefault = 0;
        const RenderingIntentAbsoluteColorimetric = 1;
        const RenderingIntentRelativeColorimetric = 2;
        const RenderingIntentPerceptual = 3;
        const RenderingIntentSaturation = 4;
    }
}

define_enum! {
    /// Color space model (`CGColorSpaceModel`).
    pub struct CGColorSpaceModel(i32) {
        const Unknown = -1;
        const Monochrome = 0;
        const RGB = 1;
        const CMYK = 2;
        const Lab = 3;
        const DeviceN = 4;
        const Indexed = 5;
        const Pattern = 6;
        const XYZ = 7;
    }
}
