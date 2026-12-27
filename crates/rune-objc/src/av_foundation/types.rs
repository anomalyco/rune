//! Enums, bitflags, and block callback aliases for `AVFoundation`.

#![allow(non_upper_case_globals)]

use crate::block::Block;
use crate::runtime::{BOOL, NSInteger, NSUInteger};

define_bitflags! {
    /// Reference-resolution restrictions passed via
    /// `AVURLAssetReferenceRestrictionsKey` (`AVAssetReferenceRestrictions`).
    pub struct AVAssetReferenceRestrictions(NSUInteger) {
        /// Allow all external references (`AVAssetReferenceRestrictionForbidNone`).
        const ForbidNone = 0;
        /// Forbid remote-to-local references (`AVAssetReferenceRestrictionForbidRemoteReferenceToLocal`).
        const ForbidRemoteReferenceToLocal = 1 << 0;
        /// Forbid local-to-remote references (`AVAssetReferenceRestrictionForbidLocalReferenceToRemote`).
        const ForbidLocalReferenceToRemote = 1 << 1;
        /// Forbid remote cross-site references (`AVAssetReferenceRestrictionForbidCrossSiteReference`).
        const ForbidCrossSiteReference = 1 << 2;
        /// Forbid local-to-local external references (`AVAssetReferenceRestrictionForbidLocalReferenceToLocal`).
        const ForbidLocalReferenceToLocal = 1 << 3;
        /// Forbid all external references outside the container (`AVAssetReferenceRestrictionForbidAll`).
        const ForbidAll = 0xFFFF;
        /// Default AVFoundation policy (`ForbidLocalReferenceToRemote`).
        const DefaultPolicy = 1 << 1;
    }
}

impl AVAssetReferenceRestrictions {
    /// Returns `true` if at least one bit set in `other` is also set in `self`.
    #[inline]
    pub const fn intersects(self, other: Self) -> bool {
        (self.0 & other.0) != 0
    }
}

define_enum! {
    /// Execution status of an `AVAssetReader` (`AVAssetReaderStatus`).
    pub struct AVAssetReaderStatus(NSInteger) {
        const Unknown = 0;
        const Reading = 1;
        const Completed = 2;
        const Failed = 3;
        const Cancelled = 4;
    }
}

define_enum! {
    /// Readiness status of an `AVPlayer` (`AVPlayerStatus`).
    pub struct AVPlayerStatus(NSInteger) {
        const Unknown = 0;
        const ReadyToPlay = 1;
        const Failed = 2;
    }
}

define_enum! {
    /// Playback progress state of an `AVPlayer` (`AVPlayerTimeControlStatus`).
    pub struct AVPlayerTimeControlStatus(NSInteger) {
        const Paused = 0;
        const WaitingToPlayAtSpecifiedRate = 1;
        const Playing = 2;
    }
}

define_enum! {
    /// Action taken when an `AVPlayerItem` reaches its end (`AVPlayerActionAtItemEnd`).
    pub struct AVPlayerActionAtItemEnd(NSInteger) {
        const Advance = 0;
        const Pause = 1;
        const None = 2;
    }
}

define_enum! {
    /// Readiness status of an `AVPlayerItem` (`AVPlayerItemStatus`).
    pub struct AVPlayerItemStatus(NSInteger) {
        const Unknown = 0;
        const ReadyToPlay = 1;
        const Failed = 2;
    }
}

define_enum! {
    /// Readiness and lifecycle status of an `AVPlayerLooper` (`AVPlayerLooperStatus`).
    pub struct AVPlayerLooperStatus(NSInteger) {
        const Unknown = 0;
        const Ready = 1;
        const Failed = 2;
        const Cancelled = 3;
    }
}

define_enum! {
    /// Capture device hardware authorization state (`AVAuthorizationStatus`).
    pub struct AVAuthorizationStatus(NSInteger) {
        const NotDetermined = 0;
        const Restricted = 1;
        const Denied = 2;
        const Authorized = 3;
    }
}

define_enum! {
    /// Physical mounting position of a capture device (`AVCaptureDevicePosition`).
    pub struct AVCaptureDevicePosition(NSInteger) {
        const Unspecified = 0;
        const Back = 1;
        const Front = 2;
    }
}

define_enum! {
    /// Audio encoder quality level for `AVEncoderAudioQualityKey` (`AVAudioQuality`).
    pub struct AVAudioQuality(NSInteger) {
        const Min = 0;
        const Low = 0x20;
        const Medium = 0x40;
        const High = 0x60;
        const Max = 0x7F;
    }
}

define_bitflags! {
    /// Options for `-[AVAudioSession setActive:withOptions:error:]`
    /// (`AVAudioSessionSetActiveOptions`).
    pub struct AVAudioSessionSetActiveOptions(NSUInteger) {
        /// Notify interrupted audio apps that they may resume playback.
        const NotifyOthersOnDeactivation = 1;
    }
}

impl AVAudioSessionSetActiveOptions {
    /// Returns `true` if at least one bit set in `other` is also set in `self`.
    #[inline]
    pub const fn intersects(self, other: Self) -> bool {
        (self.0 & other.0) != 0
    }
}

define_bitflags! {
    /// Category behavior options for `AVAudioSession`
    /// (`AVAudioSessionCategoryOptions`).
    pub struct AVAudioSessionCategoryOptions(NSUInteger) {
        const MixWithOthers = 0x1;
        const DuckOthers = 0x2;
        const AllowBluetooth = 0x4;
        const AllowBluetoothHFP = 0x4;
        const DefaultToSpeaker = 0x8;
        const InterruptSpokenAudioAndMixWithOthers = 0x11;
    }
}

impl AVAudioSessionCategoryOptions {
    /// Returns `true` if at least one bit set in `other` is also set in `self`.
    #[inline]
    pub const fn intersects(self, other: Self) -> bool {
        (self.0 & other.0) != 0
    }
}

define_enum! {
    /// Audio session interruption transition (`AVAudioSessionInterruptionType`).
    pub struct AVAudioSessionInterruptionType(NSUInteger) {
        const Ended = 0;
        const Began = 1;
    }
}

define_bitflags! {
    /// Options attached to an ended `AVAudioSession` interruption
    /// (`AVAudioSessionInterruptionOptions`).
    pub struct AVAudioSessionInterruptionOptions(NSUInteger) {
        const ShouldResume = 1;
    }
}

impl AVAudioSessionInterruptionOptions {
    /// Returns `true` if at least one bit set in `other` is also set in `self`.
    #[inline]
    pub const fn intersects(self, other: Self) -> bool {
        (self.0 & other.0) != 0
    }
}

define_enum! {
    /// Reason reported by `AVAudioSessionRouteChangeNotification`
    /// (`AVAudioSessionRouteChangeReason`).
    pub struct AVAudioSessionRouteChangeReason(NSUInteger) {
        const Unknown = 0;
        const NewDeviceAvailable = 1;
        const OldDeviceUnavailable = 2;
        const CategoryChange = 3;
        const Override = 4;
        const WakeFromSleep = 6;
        const NoSuitableRouteForCategory = 7;
        const RouteConfigurationChange = 8;
    }
}

/// Completion block receiving an Objective-C [`BOOL`] (`void (^)(BOOL)`),
/// used by `AVPlayer` async seeks and `AVCaptureDevice::request_access`.
pub type AVBoolCompletionBlock = Block<dyn Fn(BOOL) + 'static>;
