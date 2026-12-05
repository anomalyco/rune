//! Synchronous, zero-player AVFoundation metadata probe (`AVURLAsset` + `CMFormatDescription`).

#![allow(unsafe_code)]

use super::asset;
use crate::video::probe::{MediaInfo, gamut_from_cicp_primaries};
use crate::video::{Kind, MediaSource};
use objc2::rc::autoreleasepool;
use objc2::runtime::AnyObject;
use objc2_av_foundation::{AVAssetTrack, AVMediaTypeVideo};
use objc2_core_foundation::{CFString, CFType};
use objc2_core_media::{
    CMFormatDescription, kCMFormatDescriptionColorPrimaries_DCI_P3,
    kCMFormatDescriptionColorPrimaries_ITU_R_2020, kCMFormatDescriptionColorPrimaries_P3_D65,
    kCMFormatDescriptionExtension_ColorPrimaries,
};
use objc2_core_video::CVColorPrimariesGetIntegerCodePointForString;
use rune_image::ColorGamut;

/// Opens `source` with `AVURLAsset` on the caller's thread and reads container metadata without
/// creating an `AVPlayer` or `AVAssetImageGenerator`.
///
/// Local files inherit `AVAssetReferenceRestrictions::ForbidAll` from [`asset::asset`].
/// Unsupported containers (such as `.webm`, `.mkv`, or `.ogg`) fail immediately via
/// [`asset::unsupported_format`] without opening `AVFoundation`.
#[allow(deprecated)] // Synchronous track/metadata loaders match off-main-thread `asset::meta`.
pub(in crate::video) fn probe_info(source: &MediaSource, headers: &[(String, String)]) -> Result<MediaInfo, String> {
    if let Some(err) = asset::unsupported_format(source, Kind::Video) {
        return Err(err);
    }
    autoreleasepool(|_| {
        let av_asset = asset::asset(source, headers)?;
        // SAFETY: `AVMediaTypeVideo` is an immutable static AVFoundation string constant.
        let video_type = unsafe { AVMediaTypeVideo }.ok_or("AVMediaTypeVideo unavailable")?;
        // SAFETY: `av_asset` is a live `AVURLAsset` owned on this thread, and `video_type` is
        // the static `AVMediaTypeVideo` constant.
        if let Some(video_track) = unsafe { av_asset.tracksWithMediaType(video_type) }.firstObject() {
            let meta = asset::meta(&av_asset, Kind::Video)?;
            let gamut = track_gamut(&video_track);
            return Ok(MediaInfo::from_meta(meta, gamut));
        }
        let meta = asset::meta(&av_asset, Kind::Audio)
            .map_err(|_| "no playable video or audio track".to_string())?;
        Ok(MediaInfo::from_meta(meta, ColorGamut::Srgb))
    })
}

/// Inspects a video track's `CMFormatDescription` color-primaries extensions and reports
/// [`ColorGamut::DisplayP3`] when any entry uses Display P3, DCI-P3, or Rec.2020 primaries.
#[allow(deprecated)] // Synchronous `formatDescriptions` matches `asset::meta`.
fn track_gamut(track: &AVAssetTrack) -> ColorGamut {
    // SAFETY: `track` is a live `AVAssetTrack` retained from `tracksWithMediaType`.
    let descriptions = unsafe { track.formatDescriptions() };
    for index in 0..descriptions.count() {
        let item = descriptions.objectAtIndex(index);
        let raw: *const AnyObject = &*item;
        // SAFETY: `AVAssetTrack::formatDescriptions` returns CoreFoundation `CMFormatDescription`
        // objects; `downcast_ref` verifies `CFGetTypeID` before reading extensions.
        let cf: &CFType = unsafe { &*raw.cast::<CFType>() };
        let Some(desc) = cf.downcast_ref::<CMFormatDescription>() else {
            continue;
        };
        // SAFETY: `desc` is a live `CMFormatDescription` verified by `CFGetTypeID`, and
        // `kCMFormatDescriptionExtension_ColorPrimaries` is an immutable static `CFString`.
        let Some(primaries) = (unsafe { desc.extension(kCMFormatDescriptionExtension_ColorPrimaries) }) else {
            continue;
        };
        if is_wide_gamut_primaries(&primaries) {
            return ColorGamut::DisplayP3;
        }
    }
    ColorGamut::Srgb
}

fn is_wide_gamut_primaries(primaries: &CFType) -> bool {
    // SAFETY: CoreMedia color-primary constants are immutable static `CFString` references.
    let known_wide = unsafe {
        primaries == AsRef::<CFType>::as_ref(kCMFormatDescriptionColorPrimaries_P3_D65)
            || primaries == AsRef::<CFType>::as_ref(kCMFormatDescriptionColorPrimaries_DCI_P3)
            || primaries == AsRef::<CFType>::as_ref(kCMFormatDescriptionColorPrimaries_ITU_R_2020)
    };
    if known_wide {
        return true;
    }
    if let Some(name) = primaries.downcast_ref::<CFString>() {
        let code = CVColorPrimariesGetIntegerCodePointForString(Some(name));
        return gamut_from_cicp_primaries(code) == ColorGamut::DisplayP3;
    }
    false
}
