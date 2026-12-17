//! Value types, status codes, pixel-format tags, and bitflags for `CoreVideo`.

#![allow(non_upper_case_globals)]

use core::ffi::c_double;

/// CoreVideo status code (`CVReturn`; `0` is [`kCVReturnSuccess`]).
pub type CVReturn = i32;
/// CoreVideo option flags scalar (`CVOptionFlags`).
pub type CVOptionFlags = u64;
/// Four-character pixel format code (`OSType` / `FourCharCode`).
pub type OSType = u32;

pub const kCVReturnSuccess: CVReturn = 0;
pub const kCVReturnFirst: CVReturn = -6660;
pub const kCVReturnError: CVReturn = kCVReturnFirst;
pub const kCVReturnInvalidArgument: CVReturn = -6661;
pub const kCVReturnAllocationFailed: CVReturn = -6662;
pub const kCVReturnUnsupported: CVReturn = -6663;
pub const kCVReturnInvalidDisplay: CVReturn = -6670;
pub const kCVReturnDisplayLinkAlreadyRunning: CVReturn = -6671;
pub const kCVReturnDisplayLinkNotRunning: CVReturn = -6672;
pub const kCVReturnDisplayLinkCallbacksNotSet: CVReturn = -6673;
pub const kCVReturnInvalidPixelFormat: CVReturn = -6680;
pub const kCVReturnInvalidSize: CVReturn = -6681;
pub const kCVReturnInvalidPixelBufferAttributes: CVReturn = -6682;
pub const kCVReturnPixelBufferNotOpenGLCompatible: CVReturn = -6683;
pub const kCVReturnPixelBufferNotMetalCompatible: CVReturn = -6684;
pub const kCVReturnWouldExceedAllocationThreshold: CVReturn = -6689;
pub const kCVReturnPoolAllocationFailed: CVReturn = -6690;
pub const kCVReturnInvalidPoolAttributes: CVReturn = -6691;
pub const kCVReturnRetry: CVReturn = -6692;
pub const kCVReturnLast: CVReturn = -6699;

/// 32-bit ARGB pixel format (`kCVPixelFormatType_32ARGB`).
pub const kCVPixelFormatType_32ARGB: OSType = 0x0000_0020;
/// 32-bit BGRA pixel format (`'BGRA'`).
pub const kCVPixelFormatType_32BGRA: OSType = 0x4247_5241;
/// 32-bit ABGR pixel format (`'ABGR'`).
pub const kCVPixelFormatType_32ABGR: OSType = 0x4142_4752;
/// 32-bit RGBA pixel format (`'RGBA'`).
pub const kCVPixelFormatType_32RGBA: OSType = 0x5247_4241;
/// 64-bit IEEE half-float RGBA pixel format (`'RGhA'`).
pub const kCVPixelFormatType_64RGBAHalf: OSType = 0x5247_6841;
/// 128-bit IEEE float RGBA pixel format (`'RGfA'`).
pub const kCVPixelFormatType_128RGBAFloat: OSType = 0x5247_6641;
/// 8-bit single-component pixel format (`'L008'`).
pub const kCVPixelFormatType_OneComponent8: OSType = 0x4c30_3038;
/// 8-bit two-component pixel format (`'2C08'`).
pub const kCVPixelFormatType_TwoComponent8: OSType = 0x3243_3038;
/// 16-bit half-float single-component pixel format (`'L00h'`).
pub const kCVPixelFormatType_OneComponent16Half: OSType = 0x4c30_3068;
/// 16-bit half-float two-component pixel format (`'2C0h'`).
pub const kCVPixelFormatType_TwoComponent16Half: OSType = 0x3243_3068;
/// Bi-planar 8-bit 4:2:0 YpCbCr video range (`'420v'`).
pub const kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange: OSType = 0x3432_3076;
/// Bi-planar 8-bit 4:2:0 YpCbCr full range (`'420f'`).
pub const kCVPixelFormatType_420YpCbCr8BiPlanarFullRange: OSType = 0x3432_3066;
/// Bi-planar 10-bit 4:2:0 YpCbCr video range (`'x420'`).
pub const kCVPixelFormatType_420YpCbCr10BiPlanarVideoRange: OSType = 0x7834_3230;
/// Bi-planar 10-bit 4:2:0 YpCbCr full range (`'xf20'`).
pub const kCVPixelFormatType_420YpCbCr10BiPlanarFullRange: OSType = 0x7866_3230;

/// SMPTE timecode value embedded in [`CVTimeStamp`] (`CVSMPTETime`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash)]
#[allow(non_snake_case)]
pub struct CVSMPTETime {
    pub subframes: i16,
    pub subframeDivisor: i16,
    pub counter: u32,
    pub r#type: u32,
    pub flags: u32,
    pub hours: i16,
    pub minutes: i16,
    pub seconds: i16,
    pub frames: i16,
}

define_enum! {
    /// SMPTE timecode format (`CVSMPTETimeType`).
    pub struct CVSMPTETimeType(u32) {
        const Type24 = 0;
        const Type25 = 1;
        const Type30Drop = 2;
        const Type30 = 3;
        const Type2997 = 4;
        const Type2997Drop = 5;
        const Type60 = 6;
        const Type5994 = 7;
    }
}

define_bitflags! {
    /// Flags describing a [`CVSMPTETime`] (`CVSMPTETimeFlags`).
    pub struct CVSMPTETimeFlags(u32) {
        const Valid = 1 << 0;
        const Running = 1 << 1;
    }
}

define_bitflags! {
    /// Flags describing a [`CVTime`] (`CVTimeFlags`).
    pub struct CVTimeFlags(i32) {
        const IsIndefinite = 1 << 0;
    }
}

/// Rational CoreVideo time value (`CVTime`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash)]
#[allow(non_snake_case)]
pub struct CVTime {
    pub timeValue: i64,
    pub timeScale: i32,
    pub flags: i32,
}

/// Video and host clock timestamp (`CVTimeStamp`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, PartialEq)]
#[allow(non_snake_case)]
pub struct CVTimeStamp {
    pub version: u32,
    pub videoTimeScale: i32,
    pub videoTime: i64,
    pub hostTime: u64,
    pub rateScalar: c_double,
    pub videoRefreshPeriod: i64,
    pub smpteTime: CVSMPTETime,
    pub flags: u64,
    pub reserved: u64,
}

define_bitflags! {
    /// Validity flags for [`CVTimeStamp::flags`] (`CVTimeStampFlags`).
    pub struct CVTimeStampFlags(u64) {
        const VideoTimeValid = 1 << 0;
        const HostTimeValid = 1 << 1;
        const SMPTETimeValid = 1 << 2;
        const VideoRefreshPeriodValid = 1 << 3;
        const RateScalarValid = 1 << 4;
        const TopField = 1 << 16;
        const BottomField = 1 << 17;
        const VideoHostTimeValid = (1 << 0) | (1 << 1);
        const IsInterlaced = (1 << 16) | (1 << 17);
    }
}

define_enum! {
    /// Attachment propagation mode for `CVBuffer` (`CVAttachmentMode`).
    pub struct CVAttachmentMode(u32) {
        const ShouldNotPropagate = 0;
        const ShouldPropagate = 1;
    }
}

define_bitflags! {
    /// Lock flags for `CVPixelBufferLockBaseAddress` and
    /// `CVPixelBufferUnlockBaseAddress` (`CVPixelBufferLockFlags`).
    pub struct CVPixelBufferLockFlags(CVOptionFlags) {
        const ReadOnly = 0x0000_0001;
    }
}
