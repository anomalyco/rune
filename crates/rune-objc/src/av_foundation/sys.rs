//! Opaque `AVFoundation` Objective-C class wrappers, inheritance chains,
//! global string constants, and error-out helpers.

#![allow(non_upper_case_globals)]

#[cfg(all(
    feature = "core-graphics",
    feature = "core-media",
    feature = "foundation"
))]
use crate::cf::CfRef;
#[cfg(feature = "foundation")]
use crate::foundation::{FoundationResult, NSError, NSObject};
#[cfg(all(feature = "quartz-core", not(target_os = "watchos")))]
use crate::quartz_core::CALayer;
#[cfg(feature = "foundation")]
use crate::retained::Retained;
use crate::runtime::AnyObject;
#[cfg(all(feature = "foundation", any(target_os = "ios", all(feature = "core-media", not(target_os = "watchos")))))]
use crate::runtime::{BOOL, from_objc_bool};

/// Converts a `+1` retained pointer plus autoreleased `NSError *` out-parameter
/// into [`FoundationResult`].
///
/// # Safety
///
/// If `raw` is non-null, it must be `+1` retained of type `T`. Otherwise, if
/// `err` is non-null, it must be a valid autoreleased Objective-C `NSError *`.
#[cfg(feature = "foundation")]
#[inline]
pub(super) unsafe fn finish_retained_err<T>(
    raw: *mut T,
    err: *mut NSError,
) -> FoundationResult<Retained<T>> {
    // SAFETY: Caller guarantees `raw` is null or a `+1` owned `T`.
    if let Some(obj) = unsafe { Retained::from_retained(raw) } {
        Ok(obj)
    } else {
        // SAFETY: Caller guarantees `err` is null or a valid autoreleased `NSError *`.
        Err(unsafe { Retained::retain_raw(err) })
    }
}

/// Converts a `+1` CoreFoundation pointer (Create/Copy Rule) plus autoreleased
/// `NSError *` out-parameter into [`FoundationResult`].
///
/// # Safety
///
/// If `raw` is non-null, it must be `+1` retained of type `T`. Otherwise, if
/// `err` is non-null, it must be a valid autoreleased Objective-C `NSError *`.
#[cfg(all(
    feature = "core-graphics",
    feature = "core-media",
    feature = "foundation"
))]
#[inline]
pub(super) unsafe fn finish_cf_create_err<T>(
    raw: *const T,
    err: *mut NSError,
) -> FoundationResult<CfRef<T>> {
    // SAFETY: Caller guarantees `raw` is null or a `+1` owned CF object `T`.
    if let Some(obj) = unsafe { CfRef::from_create_rule(raw) } {
        Ok(obj)
    } else {
        // SAFETY: Caller guarantees `err` is null or a valid autoreleased `NSError *`.
        Err(unsafe { Retained::retain_raw(err) })
    }
}

/// Converts a `BOOL` return value plus autoreleased `NSError *` out-parameter
/// into [`FoundationResult`].
///
/// # Safety
///
/// When `ok` is `NO`, `err` must be null or a valid autoreleased `NSError *`.
#[cfg(all(feature = "foundation", any(target_os = "ios", all(feature = "core-media", not(target_os = "watchos")))))]
#[inline]
pub(super) unsafe fn finish_bool_err(ok: BOOL, err: *mut NSError) -> FoundationResult<()> {
    if from_objc_bool(ok) {
        Ok(())
    } else {
        // SAFETY: Caller guarantees `err` is null or a valid autoreleased `NSError *`.
        Err(unsafe { Retained::retain_raw(err) })
    }
}

define_objc_type! {
    /// Opaque `AVAsset` instance.
    pub struct AVAsset;
}
define_objc_type! {
    /// Opaque `AVURLAsset` instance (subclass of [`AVAsset`]).
    pub struct AVURLAsset;
}
#[cfg(not(target_os = "watchos"))]
define_objc_type! {
    /// Opaque `AVMutableComposition` instance (subclass of [`AVAsset`]; unavailable on `watchos`).
    pub struct AVMutableComposition;
}
#[cfg(not(target_os = "watchos"))]
define_objc_type! {
    /// Opaque `AVMutableCompositionTrack` instance (subclass of [`AVAssetTrack`]; unavailable on `watchos`).
    pub struct AVMutableCompositionTrack;
}
define_objc_type! {
    /// Opaque `AVAssetTrack` instance.
    pub struct AVAssetTrack;
}
define_objc_type! {
    /// Opaque `AVAssetTrackSegment` instance.
    pub struct AVAssetTrackSegment;
}
define_objc_type! {
    /// Opaque `AVAssetImageGenerator` instance.
    pub struct AVAssetImageGenerator;
}
define_objc_type! {
    /// Opaque `AVAssetReader` instance.
    pub struct AVAssetReader;
}
define_objc_type! {
    /// Opaque `AVAssetReaderOutput` abstract base instance.
    pub struct AVAssetReaderOutput;
}
define_objc_type! {
    /// Opaque `AVAssetReaderTrackOutput` instance (subclass of [`AVAssetReaderOutput`]).
    pub struct AVAssetReaderTrackOutput;
}
define_objc_type! {
    /// Opaque `AVAssetResourceLoader` instance.
    pub struct AVAssetResourceLoader;
}
define_objc_type! {
    /// Opaque `AVAssetResourceLoadingRequest` instance.
    pub struct AVAssetResourceLoadingRequest;
}
define_objc_type! {
    /// Opaque `AVAssetResourceLoadingContentInformationRequest` instance.
    pub struct AVAssetResourceLoadingContentInformationRequest;
}
define_objc_type! {
    /// Opaque `AVAssetResourceLoadingDataRequest` instance.
    pub struct AVAssetResourceLoadingDataRequest;
}
define_objc_type! {
    /// Opaque `AVPlayer` instance (access on the main thread).
    pub struct AVPlayer;
}
define_objc_type! {
    /// Opaque `AVQueuePlayer` instance (subclass of [`AVPlayer`]; access on the main thread).
    pub struct AVQueuePlayer;
}
#[cfg(not(target_os = "watchos"))]
define_objc_type! {
    /// Opaque `AVPlayerLooper` instance (access on the main thread; unavailable on `watchos`).
    pub struct AVPlayerLooper;
}
define_objc_type! {
    /// Opaque `AVPlayerItem` instance (access on the main thread).
    pub struct AVPlayerItem;
}
define_objc_type! {
    /// Opaque `AVPlayerItemOutput` base instance.
    pub struct AVPlayerItemOutput;
}
define_objc_type! {
    /// Opaque `AVPlayerItemVideoOutput` instance (subclass of [`AVPlayerItemOutput`]).
    pub struct AVPlayerItemVideoOutput;
}
#[cfg(not(target_os = "watchos"))]
define_objc_type! {
    /// Opaque `AVPlayerLayer` instance (`CALayer` subclass when `quartz-core` is enabled; unavailable on `watchos`).
    pub struct AVPlayerLayer;
}
#[cfg(any(target_os = "macos", target_os = "ios"))]
define_objc_type! {
    /// Opaque `AVCaptureDevice` instance (macOS / iOS).
    pub struct AVCaptureDevice;
}
#[cfg(any(target_os = "macos", target_os = "ios"))]
define_objc_type! {
    /// Opaque `AVCaptureDeviceDiscoverySession` instance (macOS 10.15+ / iOS 10.0+).
    pub struct AVCaptureDeviceDiscoverySession;
}
#[cfg(any(target_os = "macos", target_os = "ios"))]
define_objc_type! {
    /// Opaque `AVAudioRecorder` instance (macOS / iOS).
    pub struct AVAudioRecorder;
}
#[cfg(target_os = "ios")]
define_objc_type! {
    /// Opaque `AVAudioSession` singleton instance (iOS).
    pub struct AVAudioSession;
}

impl_objc_deref!(AVURLAsset => AVAsset);
#[cfg(not(target_os = "watchos"))]
impl_objc_deref!(AVMutableComposition => AVAsset);
#[cfg(not(target_os = "watchos"))]
impl_objc_deref!(AVMutableCompositionTrack => AVAssetTrack);
impl_objc_deref!(AVAssetReaderTrackOutput => AVAssetReaderOutput);
impl_objc_deref!(AVQueuePlayer => AVPlayer);
impl_objc_deref!(AVPlayerItemVideoOutput => AVPlayerItemOutput);
#[cfg(all(feature = "quartz-core", not(target_os = "watchos")))]
impl_objc_deref!(AVPlayerLayer => CALayer);

#[cfg(feature = "foundation")]
impl_objc_deref!(AVAsset => NSObject);
#[cfg(feature = "foundation")]
impl_objc_deref!(AVAssetTrack => NSObject);
#[cfg(feature = "foundation")]
impl_objc_deref!(AVAssetTrackSegment => NSObject);
#[cfg(feature = "foundation")]
impl_objc_deref!(AVAssetImageGenerator => NSObject);
#[cfg(feature = "foundation")]
impl_objc_deref!(AVAssetReader => NSObject);
#[cfg(feature = "foundation")]
impl_objc_deref!(AVAssetReaderOutput => NSObject);
#[cfg(feature = "foundation")]
impl_objc_deref!(AVAssetResourceLoader => NSObject);
#[cfg(feature = "foundation")]
impl_objc_deref!(AVAssetResourceLoadingRequest => NSObject);
#[cfg(feature = "foundation")]
impl_objc_deref!(AVAssetResourceLoadingContentInformationRequest => NSObject);
#[cfg(feature = "foundation")]
impl_objc_deref!(AVAssetResourceLoadingDataRequest => NSObject);
#[cfg(feature = "foundation")]
impl_objc_deref!(AVPlayer => NSObject);
#[cfg(all(feature = "foundation", not(target_os = "watchos")))]
impl_objc_deref!(AVPlayerLooper => NSObject);
#[cfg(feature = "foundation")]
impl_objc_deref!(AVPlayerItem => NSObject);
#[cfg(feature = "foundation")]
impl_objc_deref!(AVPlayerItemOutput => NSObject);
#[cfg(all(feature = "foundation", any(target_os = "macos", target_os = "ios")))]
impl_objc_deref!(AVCaptureDevice => NSObject);
#[cfg(all(feature = "foundation", any(target_os = "macos", target_os = "ios")))]
impl_objc_deref!(AVCaptureDeviceDiscoverySession => NSObject);
#[cfg(all(feature = "foundation", any(target_os = "macos", target_os = "ios")))]
impl_objc_deref!(AVAudioRecorder => NSObject);
#[cfg(all(feature = "foundation", target_os = "ios"))]
impl_objc_deref!(AVAudioSession => NSObject);

#[link(name = "AVFoundation", kind = "framework")]
unsafe extern "C" {
    pub static AVMediaTypeVideo: *const AnyObject;
    pub static AVMediaTypeAudio: *const AnyObject;
    pub static AVMediaTypeText: *const AnyObject;
    pub static AVMediaTypeClosedCaption: *const AnyObject;
    pub static AVMediaTypeSubtitle: *const AnyObject;
    pub static AVMediaTypeTimecode: *const AnyObject;
    pub static AVMediaTypeMetadata: *const AnyObject;
    pub static AVMediaTypeMuxed: *const AnyObject;
    pub static AVMediaCharacteristicContainsAlphaChannel: *const AnyObject;

    pub static AVURLAssetPreferPreciseDurationAndTimingKey: *const AnyObject;
    pub static AVURLAssetReferenceRestrictionsKey: *const AnyObject;
    #[cfg(target_os = "macos")]
    pub static AVURLAssetShouldSupportAliasDataReferencesKey: *const AnyObject;

    pub static AVPlayerItemDidPlayToEndTimeNotification: *const AnyObject;
    pub static AVPlayerItemFailedToPlayToEndTimeNotification: *const AnyObject;
    pub static AVPlayerItemPlaybackStalledNotification: *const AnyObject;
    pub static AVPlayerItemFailedToPlayToEndTimeErrorKey: *const AnyObject;

    pub static AVLayerVideoGravityResizeAspect: *const AnyObject;
    pub static AVLayerVideoGravityResizeAspectFill: *const AnyObject;
    pub static AVLayerVideoGravityResize: *const AnyObject;

    pub static AVFormatIDKey: *const AnyObject;
    pub static AVSampleRateKey: *const AnyObject;
    pub static AVNumberOfChannelsKey: *const AnyObject;
    pub static AVEncoderAudioQualityKey: *const AnyObject;
    pub static AVLinearPCMBitDepthKey: *const AnyObject;
    pub static AVLinearPCMIsFloatKey: *const AnyObject;
    pub static AVLinearPCMIsBigEndianKey: *const AnyObject;
    pub static AVLinearPCMIsNonInterleaved: *const AnyObject;

    #[cfg(target_os = "ios")]
    pub static AVAudioSessionCategoryPlayback: *const AnyObject;
    #[cfg(target_os = "ios")]
    pub static AVAudioSessionCategoryPlayAndRecord: *const AnyObject;
    #[cfg(target_os = "ios")]
    pub static AVAudioSessionModeDefault: *const AnyObject;
    #[cfg(target_os = "ios")]
    pub static AVAudioSessionModeVoiceChat: *const AnyObject;
    #[cfg(target_os = "ios")]
    pub static AVAudioSessionInterruptionNotification: *const AnyObject;
    #[cfg(target_os = "ios")]
    pub static AVAudioSessionInterruptionTypeKey: *const AnyObject;
    #[cfg(target_os = "ios")]
    pub static AVAudioSessionInterruptionOptionKey: *const AnyObject;
    #[cfg(target_os = "ios")]
    pub static AVAudioSessionRouteChangeNotification: *const AnyObject;
    #[cfg(target_os = "ios")]
    pub static AVAudioSessionRouteChangeReasonKey: *const AnyObject;
    #[cfg(target_os = "ios")]
    pub static AVAudioSessionMediaServicesWereResetNotification: *const AnyObject;
}
