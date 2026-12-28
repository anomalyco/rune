//! Value types, status codes, media-type tags, enums, and bitflags for
//! `CoreMedia`.

#![allow(non_upper_case_globals)]

use core::fmt;
use core::hash::{Hash, Hasher};

use crate::cf::CFIndex;

/// Apple status code (`MacTypes.h` `OSStatus`, `0` indicates success).
pub type OSStatus = i32;

/// Four-character code tag (`MacTypes.h` `FourCharCode`).
pub type FourCharCode = u32;

/// Signed item count (`CMItemCount`).
pub type CMItemCount = CFIndex;

/// Signed item index (`CMItemIndex`).
pub type CMItemIndex = CFIndex;

/// Persistent track identifier (`CMPersistentTrackID`).
pub type CMPersistentTrackID = i32;

/// Sentinel invalid track identifier (`kCMPersistentTrackID_Invalid`).
pub const kCMPersistentTrackID_Invalid: CMPersistentTrackID = 0;

/// Four-character media type tag (`CMMediaType`).
pub type CMMediaType = FourCharCode;

/// Video media type (`'vide'`).
pub const kCMMediaType_Video: CMMediaType = 0x7669_6465;
/// Audio media type (`'soun'`).
pub const kCMMediaType_Audio: CMMediaType = 0x736f_756e;
/// Muxed media type (`'muxx'`).
pub const kCMMediaType_Muxed: CMMediaType = 0x6d75_7878;
/// Text media type (`'text'`).
pub const kCMMediaType_Text: CMMediaType = 0x7465_7874;
/// Closed-caption media type (`'clcp'`).
pub const kCMMediaType_ClosedCaption: CMMediaType = 0x636c_6370;
/// Subtitle media type (`'sbtl'`).
pub const kCMMediaType_Subtitle: CMMediaType = 0x7362_746c;
/// Timecode media type (`'tmcd'`).
pub const kCMMediaType_TimeCode: CMMediaType = 0x746d_6364;
/// Metadata media type (`'meta'`).
pub const kCMMediaType_Metadata: CMMediaType = 0x6d65_7461;

/// `kCMFormatDescriptionError_InvalidParameter`.
pub const kCMFormatDescriptionError_InvalidParameter: OSStatus = -12710;
/// `kCMFormatDescriptionError_AllocationFailed`.
pub const kCMFormatDescriptionError_AllocationFailed: OSStatus = -12711;
/// `kCMFormatDescriptionError_ValueNotAvailable`.
pub const kCMFormatDescriptionError_ValueNotAvailable: OSStatus = -12718;

/// `kCMSampleBufferError_AllocationFailed`.
pub const kCMSampleBufferError_AllocationFailed: OSStatus = -12730;
/// `kCMSampleBufferError_RequiredParameterMissing`.
pub const kCMSampleBufferError_RequiredParameterMissing: OSStatus = -12731;
/// `kCMSampleBufferError_AlreadyHasDataBuffer`.
pub const kCMSampleBufferError_AlreadyHasDataBuffer: OSStatus = -12732;
/// `kCMSampleBufferError_BufferNotReady`.
pub const kCMSampleBufferError_BufferNotReady: OSStatus = -12733;
/// `kCMSampleBufferError_SampleIndexOutOfRange`.
pub const kCMSampleBufferError_SampleIndexOutOfRange: OSStatus = -12734;
/// `kCMSampleBufferError_Invalidated`.
pub const kCMSampleBufferError_Invalidated: OSStatus = -12744;

/// `kCMBlockBufferNoErr`.
pub const kCMBlockBufferNoErr: OSStatus = 0;
/// `kCMBlockBufferBadOffsetParameterErr`.
pub const kCMBlockBufferBadOffsetParameterErr: OSStatus = -12703;
/// `kCMBlockBufferBadLengthParameterErr`.
pub const kCMBlockBufferBadLengthParameterErr: OSStatus = -12704;

/// Maximum valid timescale for a [`CMTime`] (`kCMTimeMaxTimescale`).
pub const kCMTimeMaxTimescale: u32 = 0x7fff_ffff;

/// Numerator of a rational [`CMTime`] (`CMTimeValue`).
pub type CMTimeValue = i64;
/// Denominator of a rational [`CMTime`] (`CMTimeScale`).
pub type CMTimeScale = i32;
/// Epoch differentiating distinct [`CMTime`] timelines (`CMTimeEpoch`).
pub type CMTimeEpoch = i64;

define_bitflags! {
    /// Validity and implied-value flags for [`CMTime`] (`CMTimeFlags`).
    pub struct CMTimeFlags(u32) {
        /// The `CMTime` is valid (must be set for all non-invalid times).
        const Valid = 1 << 0;
        /// The value was rounded during arithmetic or scale conversion.
        const HasBeenRounded = 1 << 1;
        /// The time represents `+infinity` (other fields ignored).
        const PositiveInfinity = 1 << 2;
        /// The time represents `-infinity` (other fields ignored).
        const NegativeInfinity = 1 << 3;
        /// The time is indefinite (other fields ignored).
        const Indefinite = 1 << 4;
        /// Bitmask of all implied-value flags (`PositiveInfinity | NegativeInfinity | Indefinite`).
        const ImpliedValueFlagsMask = (1 << 2) | (1 << 3) | (1 << 4);
    }
}

impl CMTimeFlags {
    /// Returns `true` if at least one bit set in `other` is also set in `self`.
    #[inline]
    pub const fn intersects(self, other: Self) -> bool {
        (self.0 & other.0) != 0
    }
}

define_enum! {
    /// Rounding mode for `CMTimeConvertScale` (`CMTimeRoundingMethod`).
    pub struct CMTimeRoundingMethod(u32) {
        const RoundHalfAwayFromZero = 1;
        const RoundTowardZero = 2;
        const RoundAwayFromZero = 3;
        const QuickTime = 4;
        const RoundTowardPositiveInfinity = 5;
        const RoundTowardNegativeInfinity = 6;
        const Default = 1;
    }
}

/// Rational CoreMedia time value represented as `value / timescale` (`CMTime`).
///
/// Uses `#[repr(C, packed(4))]` to match Apple's `<CoreMedia/CMTime.h>`
/// `#pragma pack(push, 4)` layout (24 bytes, 4-byte alignment, zero interior
/// padding on 64-bit Apple targets). Because `CMTime` is packed, copy fields
/// before taking references (for example `let v = t.value;`).
///
/// [`PartialEq`] compares the four struct fields structurally. Use
/// [`CMTime::compare`] (`CMTimeCompare`) for semantic CoreMedia ordering across
/// timescales, epochs, infinities, and invalid times.
#[repr(C, packed(4))]
#[derive(Copy, Clone, Default)]
pub struct CMTime {
    pub value: CMTimeValue,
    pub timescale: CMTimeScale,
    pub flags: CMTimeFlags,
    pub epoch: CMTimeEpoch,
}

impl CMTime {
    /// Zero time (`0 / 1`, epoch `0`, `Valid`), matching `kCMTimeZero`.
    pub const ZERO: Self = Self {
        value: 0,
        timescale: 1,
        flags: CMTimeFlags::Valid,
        epoch: 0,
    };

    /// Invalid time (all zeroes), matching `kCMTimeInvalid`.
    pub const INVALID: Self = Self {
        value: 0,
        timescale: 0,
        flags: CMTimeFlags::empty(),
        epoch: 0,
    };

    /// Indefinite time (`Valid | Indefinite`), matching `kCMTimeIndefinite`.
    pub const INDEFINITE: Self = Self {
        value: 0,
        timescale: 0,
        flags: CMTimeFlags(CMTimeFlags::Valid.0 | CMTimeFlags::Indefinite.0),
        epoch: 0,
    };

    /// Positive infinity (`Valid | PositiveInfinity`), matching `kCMTimePositiveInfinity`.
    pub const POSITIVE_INFINITY: Self = Self {
        value: 0,
        timescale: 0,
        flags: CMTimeFlags(CMTimeFlags::Valid.0 | CMTimeFlags::PositiveInfinity.0),
        epoch: 0,
    };

    /// Negative infinity (`Valid | NegativeInfinity`), matching `kCMTimeNegativeInfinity`.
    pub const NEGATIVE_INFINITY: Self = Self {
        value: 0,
        timescale: 0,
        flags: CMTimeFlags(CMTimeFlags::Valid.0 | CMTimeFlags::NegativeInfinity.0),
        epoch: 0,
    };

    /// Returns `true` if `CMTimeFlags::Valid` is set (`CMTIME_IS_VALID`).
    #[inline]
    pub const fn is_valid(self) -> bool {
        (self.flags.0 & CMTimeFlags::Valid.0) != 0
    }

    /// Returns `true` if the time is invalid (`CMTIME_IS_INVALID`).
    #[inline]
    pub const fn is_invalid(self) -> bool {
        !self.is_valid()
    }

    /// Returns `true` if the time is `+infinity` (`CMTIME_IS_POSITIVE_INFINITY`).
    #[inline]
    pub const fn is_positive_infinity(self) -> bool {
        self.is_valid() && (self.flags.0 & CMTimeFlags::PositiveInfinity.0) != 0
    }

    /// Returns `true` if the time is `-infinity` (`CMTIME_IS_NEGATIVE_INFINITY`).
    #[inline]
    pub const fn is_negative_infinity(self) -> bool {
        self.is_valid() && (self.flags.0 & CMTimeFlags::NegativeInfinity.0) != 0
    }

    /// Returns `true` if the time is indefinite (`CMTIME_IS_INDEFINITE`).
    #[inline]
    pub const fn is_indefinite(self) -> bool {
        self.is_valid() && (self.flags.0 & CMTimeFlags::Indefinite.0) != 0
    }

    /// Returns `true` if the time is valid and finite (`CMTIME_IS_NUMERIC`).
    #[inline]
    pub const fn is_numeric(self) -> bool {
        (self.flags.0 & (CMTimeFlags::Valid.0 | CMTimeFlags::ImpliedValueFlagsMask.0))
            == CMTimeFlags::Valid.0
    }

    /// Returns `true` if the time is numeric and has been rounded (`CMTIME_HAS_BEEN_ROUNDED`).
    #[inline]
    pub const fn has_been_rounded(self) -> bool {
        self.is_numeric() && (self.flags.0 & CMTimeFlags::HasBeenRounded.0) != 0
    }
}

impl fmt::Debug for CMTime {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let value = self.value;
        let timescale = self.timescale;
        let flags = self.flags;
        let epoch = self.epoch;
        f.debug_struct("CMTime")
            .field("value", &value)
            .field("timescale", &timescale)
            .field("flags", &flags)
            .field("epoch", &epoch)
            .finish()
    }
}

impl PartialEq for CMTime {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        let (v1, s1, f1, e1) = (self.value, self.timescale, self.flags, self.epoch);
        let (v2, s2, f2, e2) = (other.value, other.timescale, other.flags, other.epoch);
        v1 == v2 && s1 == s2 && f1 == f2 && e1 == e2
    }
}

impl Eq for CMTime {}

impl Hash for CMTime {
    #[inline]
    fn hash<H: Hasher>(&self, state: &mut H) {
        let (v, s, f, e) = (self.value, self.timescale, self.flags, self.epoch);
        v.hash(state);
        s.hash(state);
        f.hash(state);
        e.hash(state);
    }
}

/// Time range represented as a start time and non-negative duration (`CMTimeRange`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct CMTimeRange {
    pub start: CMTime,
    pub duration: CMTime,
}

impl CMTimeRange {
    /// Returns `true` if `start` and `duration` form a valid time range (`CMTIMERANGE_IS_VALID`).
    #[inline]
    pub const fn is_valid(self) -> bool {
        self.start.is_valid()
            && self.duration.is_valid()
            && self.duration.epoch == 0
            && self.duration.value >= 0
    }

    /// Returns `true` if the time range is invalid (`CMTIMERANGE_IS_INVALID`).
    #[inline]
    pub const fn is_invalid(self) -> bool {
        !self.is_valid()
    }

    /// Returns `true` if the range is valid and either endpoint is indefinite
    /// (`CMTIMERANGE_IS_INDEFINITE`).
    #[inline]
    pub const fn is_indefinite(self) -> bool {
        self.is_valid() && (self.start.is_indefinite() || self.duration.is_indefinite())
    }
}

/// Mapping from a source [`CMTimeRange`] to a target [`CMTimeRange`] (`CMTimeMapping`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct CMTimeMapping {
    pub source: CMTimeRange,
    pub target: CMTimeRange,
}

/// Encoded video frame dimensions in pixels (`CMVideoDimensions`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct CMVideoDimensions {
    pub width: i32,
    pub height: i32,
}

impl CMVideoDimensions {
    /// Creates new video dimensions.
    #[inline]
    pub const fn new(width: i32, height: i32) -> Self {
        Self { width, height }
    }
}

/// Timing metadata for one or more samples in a `CMSampleBuffer` (`CMSampleTimingInfo`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash)]
#[allow(non_snake_case)]
pub struct CMSampleTimingInfo {
    pub duration: CMTime,
    pub presentationTimeStamp: CMTime,
    pub decodeTimeStamp: CMTime,
}
