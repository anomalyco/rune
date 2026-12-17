//! Safe helpers on [`CMTime`] and [`CMTimeRange`] backed by `CoreMedia`.

use super::sys::{
    CMTimeCompare, CMTimeConvertScale, CMTimeGetSeconds, CMTimeMake, CMTimeMakeWithEpoch,
    CMTimeMakeWithSeconds, CMTimeRangeContainsTime, CMTimeRangeEqual, CMTimeRangeFromTimeToTime,
    CMTimeRangeGetEnd, CMTimeRangeMake,
};
use super::types::{
    CMTime, CMTimeEpoch, CMTimeRange, CMTimeRoundingMethod, CMTimeScale, CMTimeValue,
};

impl CMTime {
    /// Creates a `CMTime` with `value` and `timescale` in epoch `0` (`CMTimeMake`).
    #[inline]
    pub fn make(value: CMTimeValue, timescale: CMTimeScale) -> Self {
        // SAFETY: `CMTimeMake` accepts any integer value and timescale.
        unsafe { CMTimeMake(value, timescale) }
    }

    /// Creates a `CMTime` with `value`, `timescale`, and `epoch` (`CMTimeMakeWithEpoch`).
    #[inline]
    pub fn with_epoch(value: CMTimeValue, timescale: CMTimeScale, epoch: CMTimeEpoch) -> Self {
        // SAFETY: `CMTimeMakeWithEpoch` accepts any integer value, timescale, and epoch.
        unsafe { CMTimeMakeWithEpoch(value, timescale, epoch) }
    }

    /// Creates a `CMTime` from floating-point `seconds` and `preferred_timescale`
    /// (`CMTimeMakeWithSeconds`).
    #[inline]
    pub fn with_seconds(seconds: f64, preferred_timescale: i32) -> Self {
        // SAFETY: `CMTimeMakeWithSeconds` accepts any `f64` and `i32` (returning
        // an invalid or infinite time when out of range).
        unsafe { CMTimeMakeWithSeconds(seconds, preferred_timescale) }
    }

    /// Converts this `CMTime` to seconds (`CMTimeGetSeconds`), returning `NaN`
    /// for invalid or indefinite times and `±inf` for infinities.
    #[inline]
    pub fn seconds(self) -> f64 {
        // SAFETY: `CMTimeGetSeconds` accepts any `CMTime` bit pattern.
        unsafe { CMTimeGetSeconds(self) }
    }

    /// Compares `self` and `other` semantically (`CMTimeCompare`), returning
    /// `-1` if less, `0` if equal, or `1` if greater.
    #[inline]
    pub fn compare(self, other: Self) -> i32 {
        // SAFETY: `CMTimeCompare` accepts any two `CMTime` values.
        unsafe { CMTimeCompare(self, other) }
    }

    /// Converts `self` to `new_timescale` using `method` (`CMTimeConvertScale`).
    #[inline]
    pub fn convert_scale(self, new_timescale: i32, method: CMTimeRoundingMethod) -> Self {
        // SAFETY: `CMTimeConvertScale` accepts any `CMTime`, timescale, and rounding method.
        unsafe { CMTimeConvertScale(self, new_timescale, method) }
    }
}

impl CMTimeRange {
    /// Creates a `CMTimeRange` from `start` and `duration` (`CMTimeRangeMake`).
    #[inline]
    pub fn new(start: CMTime, duration: CMTime) -> Self {
        // SAFETY: `CMTimeRangeMake` accepts any two `CMTime` values.
        unsafe { CMTimeRangeMake(start, duration) }
    }

    /// Creates a `CMTimeRange` spanning `start` to `end` (`CMTimeRangeFromTimeToTime`).
    #[inline]
    pub fn from_time_to_time(start: CMTime, end: CMTime) -> Self {
        // SAFETY: `CMTimeRangeFromTimeToTime` accepts any two `CMTime` values.
        unsafe { CMTimeRangeFromTimeToTime(start, end) }
    }

    /// Returns the end time of this range (`CMTimeRangeGetEnd`).
    #[inline]
    pub fn end(self) -> CMTime {
        // SAFETY: `CMTimeRangeGetEnd` accepts any `CMTimeRange`.
        unsafe { CMTimeRangeGetEnd(self) }
    }

    /// Returns `true` if `time` falls inside `[start, start + duration)`
    /// (`CMTimeRangeContainsTime`).
    #[inline]
    pub fn contains_time(self, time: CMTime) -> bool {
        // SAFETY: `CMTimeRangeContainsTime` accepts any `CMTimeRange` and `CMTime`.
        unsafe { CMTimeRangeContainsTime(self, time) != 0 }
    }

    /// Returns `true` if `self` and `other` are semantically equal
    /// (`CMTimeRangeEqual`).
    #[inline]
    pub fn equal(self, other: Self) -> bool {
        // SAFETY: `CMTimeRangeEqual` accepts any two `CMTimeRange` values.
        unsafe { CMTimeRangeEqual(self, other) != 0 }
    }
}
